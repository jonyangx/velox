//! 反向代理：`/proxy/{service}[/...]` → registry 健康实例（轮询负载均衡）。
//!
//! 002 五步转发管线（02-architecture §4.5.4）：①形态守卫 → ②请求分类
//! （Normal/Streaming，D-4）→ ③出站链解析（h3→h2→h1）→ ④探测分流（D-5：仅
//! 链 `[h1]` 拦截，001 语义原样）→ ⑤逐传输尝试（仅 h3 建立期失败回退）+
//! 流式回吐（空闲超时 + 在途计数 guard）。响应体一律流式（NFR-1，废除 bytes()）。
//!
//! 探测模式（trace staining，001 产物）：链解析为 `[h1]` 时，`X-Velox-Trace-Probe: 1`
//! 在 pick 之前截断，由领域模块 [`crate::probe`] 完成四步链路模拟（probe.rs 零改动）。
//! 失败隔离（§4.10）：插件同步调用 catch_unwind、异步 send 经 tokio::spawn 任务
//! 边界，panic → 插件 Failed + `plugin_failed`，进程不退出（AC-10）。

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde_json::json;
use tracing::Instrument;
use uuid::Uuid;
use velox_common::metrics::{status_class, MetricsRegistry};
use velox_common::trace::{TraceContext, REQUEST_ID_HEADER, TRACEPARENT_HEADER};

use crate::config::ServiceRoutingConfig;
use crate::plugins::{OutboundPlan, RequestCtx, Transport};
use crate::probe;
use crate::protection::CbOutcome;
use crate::stream::{FlowLimit, InflightGuard};
use crate::MeshRuntime;

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("no healthy instance for service '{0}'")]
    NoInstance(String),
    #[error("upstream request failed: {0}")]
    Upstream(String),
    /// 命中未启用/Draining 插件的形态（grpc/a2a-card）；h2 停用时的入站 h2 preface
    #[error("protocol disabled: {0}")]
    ProtocolDisabled(String),
    /// 出站链为空（无任何启用传输）
    #[error("transport unavailable: {0}")]
    TransportUnavailable(String),
    /// 请求路由经 failed 插件（形态命中或链选择/任务 panic 时）
    #[error("plugin failed: {0}")]
    PluginFailed(String),
    /// 服务级限流触发（QPS 令牌桶或最大并发信号量超限，005 FR-1）
    #[error("service '{service}' rate limited")]
    RateLimited {
        service: String,
        retry_after_secs: u64,
    },
    /// 服务级熔断器处于 Open 或 HalfOpen 探针槽位已满（005 FR-2）
    #[error("service '{service}' circuit breaker open")]
    CircuitOpen { service: String },
}

impl ProxyError {
    fn status_code(&self) -> StatusCode {
        match self {
            ProxyError::NoInstance(_) => StatusCode::NOT_FOUND,
            ProxyError::Upstream(_) => StatusCode::BAD_GATEWAY,
            ProxyError::ProtocolDisabled(_)
            | ProxyError::TransportUnavailable(_)
            | ProxyError::PluginFailed(_)
            | ProxyError::CircuitOpen { .. } => StatusCode::SERVICE_UNAVAILABLE,
            ProxyError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
        }
    }
}

impl IntoResponse for ProxyError {
    fn into_response(self) -> Response {
        let (status, code, retry_after) = match &self {
            ProxyError::NoInstance(_) => (StatusCode::NOT_FOUND, "no_healthy_instance", None),
            ProxyError::Upstream(_) => (StatusCode::BAD_GATEWAY, "upstream_error", None),
            ProxyError::ProtocolDisabled(_) => {
                (StatusCode::SERVICE_UNAVAILABLE, "protocol_disabled", None)
            }
            ProxyError::TransportUnavailable(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "transport_unavailable",
                None,
            ),
            ProxyError::PluginFailed(_) => (StatusCode::SERVICE_UNAVAILABLE, "plugin_failed", None),
            ProxyError::RateLimited {
                retry_after_secs, ..
            } => (
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                Some(*retry_after_secs),
            ),
            ProxyError::CircuitOpen { .. } => {
                (StatusCode::SERVICE_UNAVAILABLE, "circuit_open", None)
            }
        };
        let mut resp = (
            status,
            Json(json!({ "code": code, "message": self.to_string() })),
        )
            .into_response();
        if let Some(secs) = retry_after {
            if let Ok(val) = HeaderValue::from_str(&secs.to_string()) {
                resp.headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, val);
            }
        }
        resp
    }
}

/// 传输层错误（§4.3.3 回退语义的类型化）。
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// 连接建立期失败（仅 h3：握手超时/QUIC 连接错误/negcache 命中）→ 回退链内下一传输
    #[error("{0}")]
    Establishment(String),
    /// 请求已发出后的失败（一律 upstream_error，禁止重放副作用）
    #[error("{0}")]
    Send(String),
}

// —— 探测（trace staining）常量与判定（02-architecture §4.2；编译期定值，不随配置变化）——

/// 探测标记头（FR-1 触发通道）；小写，`HeaderName::from_static` 口径。
pub(crate) const PROBE_HEADER: &str = "x-velox-trace-probe";

/// 触发值：仅精确等于 "1" 触发（FR-1/E-5：缺失、为 0、其他值一律按普通转发）。
pub(crate) const PROBE_TRIGGER_VALUE: &str = "1";

/// 染色关键字（FR-4/Q1）：日志行文本固定前缀，grep 手册稳定（检索统一 `grep -F`，
/// 避免 `[` 被当正则字符组）。
pub const PROBE_LOG_KEYWORD: &str = "[vx-probe]";

// —— 元数据灰度与同区路由常量及标签解析（010 AC-2/AC-3）——

/// 元数据灰度路由请求头：指定目标实例 `version` 标签。
pub const ROUTE_VERSION_HEADER: &str = "x-velox-route-version";
/// 元数据灰度路由请求头：指定目标实例 `zone` 标签。
pub const ROUTE_ZONE_HEADER: &str = "x-velox-route-zone";
/// 元数据灰度路由请求头：逗号分隔 `k=v` 标签匹配。
pub const ROUTE_MATCH_HEADER: &str = "x-velox-route-match";

/// 解析本请求的元数据路由目标标签集与无匹配回退开关（010 AC-3）：
/// 1. 先按声明式 `svc_routing.rules` 顺序命中第一条 `(header, value)`（header 名大小写不敏感），合入其 `match_labels`；
/// 2. 再合入显式请求头（优先级更高，覆写同名键）：`X-Velox-Route-Match` → `X-Velox-Route-Version`（`version`）→ `X-Velox-Route-Zone`（`zone`）；
/// 3. `fallback_to_any` 取 `svc_routing.map_or(true, |r| r.fallback_to_any)`。
pub(crate) fn resolve_route_labels(
    headers: &HeaderMap,
    svc_routing: Option<&ServiceRoutingConfig>,
) -> (BTreeMap<String, String>, bool) {
    let mut labels = BTreeMap::new();
    let fallback_to_any = svc_routing.map_or(true, |r| r.fallback_to_any);

    if let Some(routing) = svc_routing {
        for rule in &routing.rules {
            let expected_name = rule.header.trim();
            let expected_val = rule.value.trim();
            if expected_name.is_empty() || expected_val.is_empty() {
                continue;
            }
            let Ok(header_name) = HeaderName::from_bytes(expected_name.as_bytes()) else {
                continue;
            };
            let matched = headers
                .get_all(&header_name)
                .iter()
                .any(|v| v.to_str().ok().is_some_and(|s| s.trim() == expected_val));
            if matched {
                for (k, v) in &rule.match_labels {
                    labels.insert(k.clone(), v.clone());
                }
                break;
            }
        }
    }

    for raw in headers.get_all(ROUTE_MATCH_HEADER) {
        if let Ok(text) = raw.to_str() {
            for part in text.split(',') {
                if let Some((k, v)) = part.split_once('=') {
                    let k = k.trim();
                    let v = v.trim();
                    if !k.is_empty() && !v.is_empty() {
                        labels.insert(k.to_string(), v.to_string());
                    }
                }
            }
        }
    }
    if let Some(version) = headers
        .get(ROUTE_VERSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        labels.insert("version".to_string(), version.to_string());
    }
    if let Some(zone) = headers
        .get(ROUTE_ZONE_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        labels.insert("zone".to_string(), zone.to_string());
    }

    (labels, fallback_to_any)
}

/// 是否为探测请求：头存在且值精确等于触发值（HTTP 解析层已折叠首尾空白）。
pub(crate) fn is_probe_request(headers: &HeaderMap) -> bool {
    headers
        .get(PROBE_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == PROBE_TRIGGER_VALUE)
}

/// 规整 rest 片段为以 '/' 开头的转发路径（空 rest → 空串）。
/// 兼容不同 wildcard 行为（`{*rest}` 捕获是否含前导斜杠），转发与探测共用同一口径。
pub(crate) fn normalized_forward_path(rest: &str) -> String {
    if rest.is_empty() {
        String::new()
    } else if let Some(stripped) = rest.strip_prefix('/') {
        format!("/{stripped}")
    } else {
        format!("/{rest}")
    }
}

/// 由 rest 片段与 query 构造上游目标 URL。
///
/// 提取自既有 forward() 内联逻辑，forward 与探测 step4 共用——
/// 「报告 URL == 真实转发 URL」的单一事实源（E-8 同口径解析，仅构造不发送）。
pub(crate) fn build_target_url(target_base: &str, rest: &str, query: Option<&str>) -> String {
    let mut url = format!("{}{}", target_base, normalized_forward_path(rest));
    if let Some(q) = query {
        url.push('?');
        url.push_str(q);
    }
    url
}

/// 原始入口路径推导："/proxy/{service}"（无尾路径）或 "/proxy/{service}/{rest}"
/// （含前缀，不含 query）。
pub(crate) fn original_path(service: &str, rest: &str) -> String {
    format!("/proxy/{service}{}", normalized_forward_path(rest))
}

/// hop-by-hop 头不应转发（RFC 9110/7230 §6.1）；探测报告的头名单同口径过滤。
pub(crate) fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// 请求分类（D-4 落地，§4.5.2）：决定发送通道与超时口径——
/// ① content-type 以 "application/grpc" 开头（gRPC，响应必为流式/带 trailers）
/// ② accept 头含 "text/event-stream"（SSE 类：A2A 任务流/MCP Streamable）
/// 其余 → Normal（既有总超时口径，零回归优先）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestClass {
    Normal,
    Streaming,
}

pub(crate) fn classify_request(method: &Method, headers: &HeaderMap) -> RequestClass {
    let _ = method;
    let is_grpc = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.trim()
                .to_ascii_lowercase()
                .starts_with("application/grpc")
        });
    if is_grpc {
        return RequestClass::Streaming;
    }
    let is_sse = headers
        .get(axum::http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"));
    if is_sse {
        return RequestClass::Streaming;
    }
    RequestClass::Normal
}

/// 过滤请求侧 hop-by-hop 头（既有内联逻辑提取成函数，五步管线统一入口）。
pub(crate) fn filter_request_headers(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        if is_hop_by_hop(name) {
            continue;
        }
        out.append(name.clone(), value.clone());
    }
    out
}

// —— 数据面 Prometheus 指标名、帮助文本与 RAII 在途计数守卫（006）——

const METRIC_REQUESTS_TOTAL: &str = "velox_mesh_requests_total";
const HELP_REQUESTS_TOTAL: &str = "Total proxied HTTP requests handled by velox-mesh";
const METRIC_REQUEST_DURATION_SECONDS: &str = "velox_mesh_request_duration_seconds";
const HELP_REQUEST_DURATION_SECONDS: &str = "End-to-end proxy request duration in seconds";
const METRIC_INFLIGHT_REQUESTS: &str = "velox_mesh_inflight_requests";
const HELP_INFLIGHT_REQUESTS: &str = "Currently in-flight proxy requests per service";

/// 在途代理请求 RAII 守卫：进入真实代理时 +1，任意返回路径或 Future 取消时 Drop 自动 -1。
struct InflightMetricsGuard {
    metrics: Arc<MetricsRegistry>,
    service: String,
}

impl InflightMetricsGuard {
    fn enter(metrics: Arc<MetricsRegistry>, service: String) -> Self {
        metrics.add_gauge(
            METRIC_INFLIGHT_REQUESTS,
            HELP_INFLIGHT_REQUESTS,
            &[("service", service.as_str())],
            1,
        );
        Self { metrics, service }
    }
}

impl Drop for InflightMetricsGuard {
    fn drop(&mut self) {
        self.metrics.add_gauge(
            METRIC_INFLIGHT_REQUESTS,
            HELP_INFLIGHT_REQUESTS,
            &[("service", self.service.as_str())],
            -1,
        );
    }
}

fn record_proxy_metrics(
    metrics: &MetricsRegistry,
    service: &str,
    protocol: &'static str,
    status: u16,
    started: Instant,
) {
    let sc = status_class(status);
    metrics.inc_counter(
        METRIC_REQUESTS_TOTAL,
        HELP_REQUESTS_TOTAL,
        &[
            ("service", service),
            ("protocol", protocol),
            ("status_class", sc),
        ],
        1,
    );
    metrics.observe_histogram(
        METRIC_REQUEST_DURATION_SECONDS,
        HELP_REQUEST_DURATION_SECONDS,
        &[("service", service)],
        started.elapsed().as_secs_f64(),
    );
}

/// 入口：`/proxy/{service}`（无尾路径）。
#[allow(clippy::too_many_arguments)]
pub async fn proxy_root(
    State(rt): State<Arc<MeshRuntime>>,
    Path(service): Path<String>,
    trace_ext: Option<Extension<TraceContext>>,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Result<Response, ProxyError> {
    let trace_ctx = trace_ext
        .map(|Extension(ctx)| ctx)
        .unwrap_or_else(|| TraceContext::from_headers(&headers));
    forward(
        rt,
        service,
        String::new(),
        trace_ctx,
        method,
        headers,
        query,
        body,
    )
    .await
}

/// 入口：`/proxy/{service}/{*rest}`（带尾路径）。
#[allow(clippy::too_many_arguments)]
pub async fn proxy_rest(
    State(rt): State<Arc<MeshRuntime>>,
    Path((service, rest)): Path<(String, String)>,
    trace_ext: Option<Extension<TraceContext>>,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Result<Response, ProxyError> {
    let trace_ctx = trace_ext
        .map(|Extension(ctx)| ctx)
        .unwrap_or_else(|| TraceContext::from_headers(&headers));
    forward(rt, service, rest, trace_ctx, method, headers, query, body).await
}

#[allow(clippy::too_many_arguments)]
async fn forward(
    rt: Arc<MeshRuntime>,
    service: String,
    rest: String,
    trace_ctx: TraceContext,
    method: Method,
    headers: HeaderMap,
    query: Option<String>,
    body: Bytes,
) -> Result<Response, ProxyError> {
    let started = Instant::now();
    let plugins = Arc::clone(&rt.plugins);
    let path = normalized_forward_path(&rest);
    let ctx = RequestCtx {
        method: &method,
        headers: &headers,
        path: &path,
    };

    // ① 形态守卫（§4.4.3/KD-7）：命中未启用/Draining 插件 → 503 protocol_disabled；
    //    failed 插件命中 → 503 plugin_failed；classify panic → Failed + plugin_failed
    let form_hits = match plugins.check_forms_and_collect(&ctx) {
        Ok(hits) => hits,
        Err(err) => {
            let code = err.status_code().as_u16();
            record_proxy_metrics(&rt.metrics, &service, "guard", code, started);
            tracing::warn!(
                service = %service,
                protocol = "guard",
                status = code,
                error = %err,
                "proxy request failed"
            );
            return Err(err);
        }
    };

    // ② 请求分类（D-4）：发送通道与超时口径（Normal=总超时 / Streaming=空闲超时）
    let class = classify_request(&method, &headers);

    // ③ 出站链解析（§4.3.4）：空链 → 503 transport_unavailable
    let plan = match plugins.resolve_outbound(class) {
        Ok(plan) => plan,
        Err(err) => {
            let code = err.status_code().as_u16();
            record_proxy_metrics(&rt.metrics, &service, "guard", code, started);
            tracing::warn!(
                service = %service,
                protocol = "guard",
                status = code,
                error = %err,
                "proxy request failed"
            );
            return Err(err);
        }
    };

    // ④ 探测分流（D-5）：仅链 == [h1] 时拦截（001 分支原样，probe.rs 零改动；
    //    在 pick() 之前分流、转发前截断——上游请求数增量恒为 0，且零业务指标污染）；
    //    其余路径探测头按普通头透传（hop-by-hop 名单不含它）
    if plan.is_h1_only() && is_probe_request(&headers) {
        let report = probe::run_probe(
            &rt.mesh,
            &service,
            &rest,
            &method,
            &headers,
            query.as_deref(),
        );
        return Ok((StatusCode::OK, Json(report)).into_response());
    }

    // ⑤ 真实代理路径：在途计数 RAII 守卫 + RED 指标记账
    let _inflight = InflightMetricsGuard::enter(Arc::clone(&rt.metrics), service.clone());
    let metrics = Arc::clone(&rt.metrics);
    match execute_proxy(
        rt,
        &service,
        &rest,
        &trace_ctx,
        &method,
        &headers,
        query.as_deref(),
        body,
        class,
        &plan,
        &form_hits,
    )
    .await
    {
        Ok((resp, protocol)) => {
            record_proxy_metrics(
                &metrics,
                &service,
                protocol,
                resp.status().as_u16(),
                started,
            );
            Ok(resp)
        }
        Err((err, protocol)) => {
            let code = err.status_code().as_u16();
            record_proxy_metrics(&metrics, &service, protocol, code, started);
            tracing::warn!(
                service = %service,
                protocol = protocol,
                status = code,
                error = %err,
                "proxy request failed"
            );
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_proxy(
    rt: Arc<MeshRuntime>,
    service: &str,
    rest: &str,
    trace_ctx: &TraceContext,
    method: &Method,
    headers: &HeaderMap,
    query: Option<&str>,
    body: Bytes,
    class: RequestClass,
    plan: &OutboundPlan,
    form_hits: &[String],
) -> Result<(Response, &'static str), (ProxyError, &'static str)> {
    let plugins = Arc::clone(&rt.plugins);

    // 流量韧性保护链（005 FR-1~FR-5）：限流 → 熔断 → 选例 + 安全重试循环 → 逐传输尝试 → 流式回吐
    let sp = rt.protection.resolve(service);
    let lease = sp.try_acquire_rate_limit().map_err(|rej| {
        (
            ProxyError::RateLimited {
                service: service.to_string(),
                retry_after_secs: rej.retry_after_secs,
            },
            "protection",
        )
    })?;
    let cb_permit = sp.before_circuit_request().map_err(|_| {
        (
            ProxyError::CircuitOpen {
                service: service.to_string(),
            },
            "protection",
        )
    })?;
    sp.record_retry_request();

    let request_deadline = Instant::now() + rt.request_timeout;
    let max_retries = sp.max_retries();
    let mut filtered_headers = filter_request_headers(headers);
    // W3C traceparent / x-request-id 下游透传（006：覆盖入站 traceparent 为同 trace_id 子级 span）
    if let Ok(val) = HeaderValue::from_str(&trace_ctx.child_traceparent()) {
        filtered_headers.insert(HeaderName::from_static(TRACEPARENT_HEADER), val);
    }
    if let Ok(val) = HeaderValue::from_str(&trace_ctx.request_id) {
        filtered_headers.insert(HeaderName::from_static(REQUEST_ID_HEADER), val);
    }

    // 应用插件在途 guard（a2a-card 命中等）：覆盖整个转发请求（跨重试与回退连续，
    // fork 出等价句柄附着各次尝试的 body，drain 收敛依据 §4.9.3）
    let app_guards: Vec<InflightGuard> = form_hits
        .iter()
        .filter_map(|name| plugins.acquire_inflight(name))
        .collect();

    let mut excluded: HashSet<Uuid> = HashSet::new();
    let mut last_response: Option<(Response, &'static str)> = None;
    let mut last_error: Option<(String, &'static str)> = None;

    // 010 元数据灰度与同区优先路由上下文（一次短读锁取当前生效配置）
    let (preferred_zone, svc_routing) = rt.protection.routing_context(service);
    let (required_labels, fallback_to_any) = resolve_route_labels(headers, svc_routing.as_ref());

    for attempt in 0..=max_retries {
        let picked =
            rt.mesh
                .discovery
                .pick_with_policy(service, sp.lb_strategy, &excluded, |eps| {
                    let healthy = sp.filter_outliers(eps);
                    if healthy.is_empty()
                        || (required_labels.is_empty() && preferred_zone.is_empty())
                    {
                        return healthy;
                    }
                    rt.mesh.discovery.with_metadata(|meta_map| {
                        let mut candidates = if required_labels.is_empty() {
                            healthy
                        } else {
                            let matched: Vec<_> = healthy
                                .iter()
                                .filter(|ep| {
                                    meta_map.get(&ep.instance_id).is_some_and(|m| {
                                        required_labels
                                            .iter()
                                            .all(|(k, v)| m.get(k).is_some_and(|mv| mv == v))
                                    })
                                })
                                .cloned()
                                .collect();
                            if !matched.is_empty() {
                                matched
                            } else if fallback_to_any {
                                healthy
                            } else {
                                return Vec::new();
                            }
                        };

                        if !preferred_zone.is_empty() && !required_labels.contains_key("zone") {
                            let same_zone: Vec<_> = candidates
                                .iter()
                                .filter(|ep| {
                                    meta_map
                                        .get(&ep.instance_id)
                                        .and_then(|m| m.get("zone"))
                                        .is_some_and(|z| z.as_str() == preferred_zone.as_str())
                                })
                                .cloned()
                                .collect();
                            if !same_zone.is_empty() {
                                candidates = same_zone;
                            }
                        }

                        candidates
                    })
                });
        let Some((target, inst_guard)) = picked else {
            if attempt == 0 {
                cb_permit.cancel();
                return Err((ProxyError::NoInstance(service.to_string()), "protection"));
            }
            // 重试轮已无其余可用候选实例，退出循环并回报上一轮失败结果
            break;
        };

        let url = build_target_url(&target.base_url(), rest, query);
        tracing::debug!(
            service = %service,
            target = %target.base_url(),
            chain = ?plan.chain(),
            class = ?class,
            attempt = attempt,
            "proxying request"
        );

        let mut attempt_outcome = AttemptOutcome::TransportUnavailable("guard");
        for transport in plan.chain().iter().copied() {
            let proto = transport.as_str();
            let Some(tguard) = plugins.acquire_inflight(proto) else {
                continue;
            };
            attempt_outcome = AttemptOutcome::TransportUnavailable(proto);
            let mut guards: Vec<InflightGuard> =
                app_guards.iter().map(InflightGuard::fork).collect();
            guards.push(tguard);
            guards.push(inst_guard.fork());
            let cancel = plugins.cancel_receiver(proto);

            let handle = tokio::spawn(
                dispatch_send(DispatchParams {
                    rt: Arc::clone(&rt),
                    transport,
                    target_host: target.address.clone(),
                    target_port: target.port,
                    method: method.clone(),
                    url: url.clone(),
                    headers: filtered_headers.clone(),
                    body: body.clone(),
                    class,
                    request_deadline: (class == RequestClass::Normal).then_some(request_deadline),
                    cancel,
                    guards,
                })
                .instrument(tracing::Span::current()),
            );

            match handle.await {
                Ok(Ok(resp)) => {
                    attempt_outcome = AttemptOutcome::Response(resp, proto);
                    break;
                }
                Ok(Err(TransportError::Establishment(reason))) if transport.is_h3() => {
                    // 仅 h3 连接建立期失败回退链内下一传输（§4.3.3；negcache 已在传输侧落）
                    tracing::warn!(
                        transport = proto,
                        target = %target.base_url(),
                        reason = %reason,
                        "h3 establishment failed, falling back to next transport"
                    );
                    continue;
                }
                Ok(Err(e)) => {
                    attempt_outcome = AttemptOutcome::UpstreamError(e.to_string(), proto);
                    break;
                }
                // 任务边界 panic 隔离（§4.10.1）：传输插件置 Failed + 本请求 plugin_failed，
                // 进程不退出，核心转发与其他协议不受影响（AC-10 前半）
                Err(join_err) if join_err.is_panic() => {
                    let reason = format!("传输 {proto} 转发任务 panic：{join_err}");
                    tracing::error!(transport = proto, reason = %reason, "plugin_failed");
                    plugins.mark_failed(proto, reason.clone());
                    attempt_outcome = AttemptOutcome::PluginFailed(reason, proto);
                    break;
                }
                Err(_) => {
                    attempt_outcome = AttemptOutcome::UpstreamError(
                        format!("传输 {proto} 转发任务被取消"),
                        proto,
                    );
                    break;
                }
            }
        }
        // 本轮局部实例 guard 在此释放；若本次尝试返回响应，响应流已持有 fork 句柄直至流结束
        drop(inst_guard);

        match attempt_outcome {
            AttemptOutcome::Response(resp, proto) => {
                let status = resp.status();
                if status.is_server_error() {
                    if (502..=504).contains(&status.as_u16()) {
                        sp.record_outlier_failure(target.instance_id);
                    }
                    let remaining = request_deadline.saturating_duration_since(Instant::now());
                    let can_retry = sp.retry_policy.as_ref().is_some_and(|retry| {
                        retry.is_retryable_status(status.as_u16())
                            && retry.is_eligible(class, method, attempt, remaining)
                            && has_other_candidate(
                                &rt.mesh.discovery,
                                service,
                                &excluded,
                                target.instance_id,
                            )
                            && retry.try_consume_budget()
                    });
                    if can_retry {
                        tracing::debug!(
                            service = %service,
                            instance_id = %target.instance_id,
                            status = status.as_u16(),
                            attempt = attempt,
                            "retrying request on another instance after server error"
                        );
                        excluded.insert(target.instance_id);
                        last_response = Some((resp, proto));
                        last_error = None;
                        continue;
                    }
                    cb_permit.record_outcome(CbOutcome::Failure);
                    return Ok((crate::stream::attach_lease(resp, lease), proto));
                }

                sp.record_outlier_success(target.instance_id);
                cb_permit.record_outcome(CbOutcome::Success);
                return Ok((crate::stream::attach_lease(resp, lease), proto));
            }
            AttemptOutcome::UpstreamError(err_msg, proto) => {
                sp.record_outlier_failure(target.instance_id);
                let remaining = request_deadline.saturating_duration_since(Instant::now());
                let can_retry = sp.retry_policy.as_ref().is_some_and(|retry| {
                    retry.is_eligible(class, method, attempt, remaining)
                        && has_other_candidate(
                            &rt.mesh.discovery,
                            service,
                            &excluded,
                            target.instance_id,
                        )
                        && retry.try_consume_budget()
                });
                if can_retry {
                    tracing::debug!(
                        service = %service,
                        instance_id = %target.instance_id,
                        error = %err_msg,
                        attempt = attempt,
                        "retrying request on another instance after upstream error"
                    );
                    excluded.insert(target.instance_id);
                    last_error = Some((err_msg, proto));
                    last_response = None;
                    continue;
                }
                cb_permit.record_outcome(CbOutcome::Failure);
                return Err((ProxyError::Upstream(err_msg), proto));
            }
            AttemptOutcome::PluginFailed(reason, proto) => {
                cb_permit.cancel();
                return Err((ProxyError::PluginFailed(reason), proto));
            }
            AttemptOutcome::TransportUnavailable(proto) => {
                cb_permit.cancel();
                return Err((
                    ProxyError::TransportUnavailable(format!(
                        "服务 '{service}' 出站链内无可用传输（h3 建立失败且无其余传输）"
                    )),
                    proto,
                ));
            }
        }
    }

    cb_permit.record_outcome(CbOutcome::Failure);
    if let Some((resp, proto)) = last_response {
        return Ok((crate::stream::attach_lease(resp, lease), proto));
    }
    if let Some((err_msg, proto)) = last_error {
        return Err((ProxyError::Upstream(err_msg), proto));
    }
    Err((ProxyError::NoInstance(service.to_string()), "protection"))
}

/// 单实例出站尝试的内部归结形态（携带实际传输协议名用于低基数指标标签）。
enum AttemptOutcome {
    Response(Response, &'static str),
    UpstreamError(String, &'static str),
    PluginFailed(String, &'static str),
    TransportUnavailable(&'static str),
}

/// 检查快照中是否还存在除 `excluded` 与 `current_id` 之外的其他候选实例，
/// 避免仅剩 0 个替代实例时误消耗重试预算。
fn has_other_candidate(
    discovery: &crate::discovery::Discovery,
    service: &str,
    excluded: &HashSet<Uuid>,
    current_id: Uuid,
) -> bool {
    let snap = discovery.snapshot();
    snap.services.get(service).is_some_and(|eps| {
        eps.iter()
            .any(|e| e.instance_id != current_id && !excluded.contains(&e.instance_id))
    })
}

/// 单次传输尝试的入参包（tokio::spawn 任务边界要求 'static）。
struct DispatchParams {
    rt: Arc<MeshRuntime>,
    transport: Transport,
    target_host: String,
    target_port: u16,
    method: Method,
    url: String,
    headers: HeaderMap,
    body: Bytes,
    class: RequestClass,
    /// Normal 分类请求的全局总截止时刻（含跨实例重试，TC-4.5）；Streaming 为 None
    request_deadline: Option<std::time::Instant>,
    cancel: Option<tokio::sync::watch::Receiver<bool>>,
    guards: Vec<InflightGuard>,
}

/// 传输分发（在任务边界内执行；panic 被 JoinHandle 捕获，§4.10.1）。
async fn dispatch_send(params: DispatchParams) -> Result<Response, TransportError> {
    let DispatchParams {
        rt,
        transport,
        target_host,
        target_port,
        method,
        url,
        headers,
        body,
        class,
        request_deadline,
        cancel,
        guards,
    } = params;

    match transport {
        Transport::H1 => {
            let client = match class {
                // Normal：既有 legacy client（client 级总超时封顶，零回归语义）
                RequestClass::Normal => rt.mesh.http.clone(),
                // Streaming：无总超时通道 + 空闲超时口径（D-4）
                RequestClass::Streaming => rt.http_stream.clone(),
            };
            let idle = match class {
                RequestClass::Normal => request_deadline.map(FlowLimit::Deadline),
                RequestClass::Streaming => Some(FlowLimit::Idle(rt.stream_idle_timeout)),
            };
            let send_fut = crate::plugins::h1::send(crate::plugins::h1::H1SendParams {
                client,
                method,
                url,
                headers,
                body,
                idle,
                cancel,
                guards,
            });
            match request_deadline {
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        return Err(TransportError::Send(
                            "h1 request deadline exceeded".to_string(),
                        ));
                    }
                    match tokio::time::timeout(remaining, send_fut).await {
                        Ok(res) => res,
                        Err(_elapsed) => Err(TransportError::Send(
                            "h1 request deadline exceeded".to_string(),
                        )),
                    }
                }
                None => send_fut.await,
            }
        }
        Transport::H2 => {
            let plugin = rt
                .plugins
                .instance_of(transport.as_str())
                .ok_or_else(|| TransportError::Send("h2 插件实例不在位（状态异常）".to_string()))?;
            let h2 = plugin
                .as_any()
                .downcast_ref::<crate::plugins::h2::H2Plugin>()
                .ok_or_else(|| {
                    TransportError::Send("h2 插件实例类型异常（内部不变量破坏）".to_string())
                })?;
            let client = h2
                .client()
                .ok_or_else(|| {
                    TransportError::Send("h2 出站 client 未构建（插件状态异常）".to_string())
                })?
                .clone();
            let idle = match class {
                RequestClass::Normal => request_deadline.map(FlowLimit::Deadline),
                RequestClass::Streaming => Some(FlowLimit::Idle(rt.stream_idle_timeout)),
            };
            crate::plugins::h2::send(crate::plugins::h2::H2SendParams {
                client,
                method,
                url,
                headers,
                body,
                deadline: request_deadline,
                idle,
                cancel,
                guards,
            })
            .await
        }
        Transport::H3 => {
            let plugin = rt.plugins.instance_of(transport.as_str()).ok_or_else(|| {
                TransportError::Establishment("h3 插件实例不在位（状态异常）".to_string())
            })?;
            let h3 = plugin
                .as_any()
                .downcast_ref::<crate::plugins::h3::H3Plugin>()
                .ok_or_else(|| {
                    TransportError::Establishment(
                        "h3 插件实例类型异常（内部不变量破坏）".to_string(),
                    )
                })?;
            let endpoint = h3
                .endpoint()
                .ok_or_else(|| {
                    TransportError::Establishment("h3 endpoint 未构建（插件状态异常）".to_string())
                })?
                .clone();
            let handshake_timeout = match request_deadline {
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        return Err(TransportError::Send(
                            "h3 request deadline exceeded".to_string(),
                        ));
                    }
                    h3.handshake_timeout().min(remaining)
                }
                None => h3.handshake_timeout(),
            };
            let idle = match class {
                RequestClass::Normal => request_deadline.map(FlowLimit::Deadline),
                RequestClass::Streaming => Some(FlowLimit::Idle(rt.stream_idle_timeout)),
            };
            crate::plugins::h3::send(crate::plugins::h3::H3SendParams {
                endpoint,
                negcache: h3.negcache_handle(),
                handshake_timeout,
                host: target_host,
                port: target_port,
                method,
                url,
                headers,
                body,
                head_deadline: request_deadline,
                idle,
                cancel,
                guards,
            })
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{builtin_factories, PluginRegistry};

    #[test]
    fn probe_trigger_requires_exact_value_one() {
        // E-5：缺失 / 值 0 / 任意非触发值 → 普通转发；仅精确 "1" 触发
        let mut headers = HeaderMap::new();
        assert!(!is_probe_request(&headers), "头缺失应为普通转发");

        headers.insert(PROBE_HEADER, HeaderValue::from_static("0"));
        assert!(!is_probe_request(&headers));
        headers.insert(PROBE_HEADER, HeaderValue::from_static("on"));
        assert!(!is_probe_request(&headers));
        headers.insert(PROBE_HEADER, HeaderValue::from_static("1"));
        assert!(is_probe_request(&headers));

        // 头名大小写不敏感（HTTP 语义）
        let mut upper = HeaderMap::new();
        upper.insert("X-Velox-Trace-Probe", HeaderValue::from_static("1"));
        assert!(is_probe_request(&upper));
    }

    #[test]
    fn target_url_matches_forward_semantics() {
        assert_eq!(
            build_target_url("http://10.0.0.1:9000", "api/v1/ping", None),
            "http://10.0.0.1:9000/api/v1/ping"
        );
        assert_eq!(
            build_target_url("http://10.0.0.1:9000", "/api/v1/ping", None),
            "http://10.0.0.1:9000/api/v1/ping"
        );
        assert_eq!(
            build_target_url("http://10.0.0.1:9000", "", None),
            "http://10.0.0.1:9000"
        );
        assert_eq!(
            build_target_url("http://10.0.0.1:9000", "ping", Some("a=1&b=%20")),
            "http://10.0.0.1:9000/ping?a=1&b=%20"
        );
    }

    #[test]
    fn original_path_covers_both_entry_shapes() {
        assert_eq!(original_path("svc", ""), "/proxy/svc");
        assert_eq!(
            original_path("svc", "api/v1/ping"),
            "/proxy/svc/api/v1/ping"
        );
        assert_eq!(
            original_path("svc", "/api/v1/ping"),
            "/proxy/svc/api/v1/ping"
        );
    }

    // —— §6.1 新增：分类判定两态 ——

    #[test]
    fn classify_grpc_content_type_is_streaming() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "content-type",
            HeaderValue::from_static("application/grpc+proto"),
        );
        assert_eq!(
            classify_request(&Method::POST, &headers),
            RequestClass::Streaming
        );
    }

    #[test]
    fn classify_sse_accept_is_streaming() {
        let mut headers = HeaderMap::new();
        headers.insert("accept", HeaderValue::from_static("text/event-stream"));
        assert_eq!(
            classify_request(&Method::GET, &headers),
            RequestClass::Streaming
        );
        // 混合 accept 亦命中（contains 口径，A2A/MCP 客户端常见）
        let mut mixed = HeaderMap::new();
        mixed.insert(
            "accept",
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        assert_eq!(
            classify_request(&Method::GET, &mixed),
            RequestClass::Streaming
        );
    }

    #[test]
    fn classify_plain_request_is_normal() {
        let mut headers = HeaderMap::new();
        headers.insert("accept", HeaderValue::from_static("application/json"));
        assert_eq!(
            classify_request(&Method::GET, &headers),
            RequestClass::Normal
        );
        assert_eq!(
            classify_request(&Method::GET, &HeaderMap::new()),
            RequestClass::Normal
        );
    }

    #[test]
    fn classify_is_case_insensitive() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("APPLICATION/GRPC"));
        assert_eq!(
            classify_request(&Method::POST, &headers),
            RequestClass::Streaming
        );
        let mut sse = HeaderMap::new();
        sse.insert("accept", HeaderValue::from_static("TEXT/EVENT-STREAM"));
        assert_eq!(
            classify_request(&Method::GET, &sse),
            RequestClass::Streaming
        );
    }

    // —— §6.1 新增：错误码映射（稳定 code 契约，§4.10.4 总表） ——

    fn error_code_of(err: ProxyError) -> u16 {
        err.into_response().status().as_u16()
    }

    #[test]
    fn proxy_error_code_mapping_full_table() {
        assert_eq!(error_code_of(ProxyError::NoInstance("s".into())), 404);
        assert_eq!(error_code_of(ProxyError::Upstream("e".into())), 502);
        assert_eq!(error_code_of(ProxyError::ProtocolDisabled("g".into())), 503);
        assert_eq!(
            error_code_of(ProxyError::TransportUnavailable("t".into())),
            503
        );
        assert_eq!(error_code_of(ProxyError::PluginFailed("p".into())), 503);
        let rl_resp = ProxyError::RateLimited {
            service: "s".into(),
            retry_after_secs: 3,
        }
        .into_response();
        assert_eq!(rl_resp.status().as_u16(), 429);
        assert_eq!(
            rl_resp
                .headers()
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("3")
        );
        assert_eq!(
            error_code_of(ProxyError::CircuitOpen {
                service: "s".into()
            }),
            503
        );
    }

    #[tokio::test]
    async fn proxy_error_codes_are_stable_identifiers() {
        for (err, expected) in [
            (ProxyError::NoInstance("svc".into()), "no_healthy_instance"),
            (ProxyError::Upstream("boom".into()), "upstream_error"),
            (
                ProxyError::ProtocolDisabled("grpc".into()),
                "protocol_disabled",
            ),
            (
                ProxyError::TransportUnavailable("none".into()),
                "transport_unavailable",
            ),
            (ProxyError::PluginFailed("h2".into()), "plugin_failed"),
            (
                ProxyError::RateLimited {
                    service: "svc".into(),
                    retry_after_secs: 2,
                },
                "rate_limited",
            ),
            (
                ProxyError::CircuitOpen {
                    service: "svc".into(),
                },
                "circuit_open",
            ),
        ] {
            let resp = err.into_response();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["code"], expected, "稳定 code：{expected}");
            assert!(value["message"].is_string());
        }
    }

    // —— §6.1 新增：探测拦截仅 [h1] 链（D-5） ——

    fn plan_from(registry: &PluginRegistry, class: RequestClass) -> OutboundPlan {
        registry
            .resolve_outbound(class)
            .expect("h1 默认启用，链非空")
    }

    #[test]
    fn probe_intercepts_only_h1_only_chain() {
        let mut headers = HeaderMap::new();
        headers.insert(PROBE_HEADER, HeaderValue::from_static("1"));
        assert!(is_probe_request(&headers));

        // 链形状判定（经真实注册表解析）：[h1] 拦截；含 h2/h3 不拦截（探测头按普通头透传）
        let cfg = crate::config::PluginsConfig::default();
        let h1_only = plan_from(
            &crate::plugins::PluginRegistry::new(&cfg, builtin_factories()).expect("默认配置合法"),
            RequestClass::Normal,
        );
        assert!(h1_only.is_h1_only());

        let cfg = crate::config::PluginsConfig {
            enabled: vec!["h1".into(), "h2".into()],
            ..crate::config::PluginsConfig::default()
        };
        let h2_first = plan_from(
            &crate::plugins::PluginRegistry::new(&cfg, builtin_factories()).expect("配置合法"),
            RequestClass::Normal,
        );
        assert!(!h2_first.is_h1_only());

        let cfg = crate::config::PluginsConfig {
            enabled: vec!["h1".into(), "h2".into(), "h3".into()],
            ..crate::config::PluginsConfig::default()
        };
        let h3_first = plan_from(
            &crate::plugins::PluginRegistry::new(&cfg, builtin_factories()).expect("配置合法"),
            RequestClass::Normal,
        );
        assert!(!h3_first.is_h1_only());
    }

    #[test]
    fn filter_request_headers_drops_hop_by_hop_keeps_probe() {
        let mut headers = HeaderMap::new();
        headers.insert("connection", HeaderValue::from_static("close"));
        headers.insert("x-custom", HeaderValue::from_static("v"));
        headers.insert(PROBE_HEADER, HeaderValue::from_static("1"));
        let out = filter_request_headers(&headers);
        assert!(!out.contains_key("connection"));
        assert!(out.contains_key("x-custom"));
        // D-5：新协议路径上探测头按普通头透传（不在 hop-by-hop 名单）
        assert!(out.contains_key(PROBE_HEADER));
    }

    // —— 010：元数据路由标签解析（声明式规则 + 显式请求头覆写 + fallback_to_any） ——

    #[test]
    fn resolve_route_labels_defaults_and_explicit_headers() {
        let (labels, fallback) = resolve_route_labels(&HeaderMap::new(), None);
        assert!(labels.is_empty());
        assert!(fallback);

        let mut headers = HeaderMap::new();
        headers.insert(
            ROUTE_MATCH_HEADER,
            HeaderValue::from_static(
                " env = canary , invalid_seg , =empty_k , empty_v= , tier=beta ",
            ),
        );
        headers.insert(ROUTE_VERSION_HEADER, HeaderValue::from_static(" v2 "));
        headers.insert(ROUTE_ZONE_HEADER, HeaderValue::from_static("az-a"));

        let (labels, fallback) = resolve_route_labels(&headers, None);
        assert!(fallback);
        assert_eq!(
            labels,
            BTreeMap::from([
                ("env".to_string(), "canary".to_string()),
                ("tier".to_string(), "beta".to_string()),
                ("version".to_string(), "v2".to_string()),
                ("zone".to_string(), "az-a".to_string()),
            ])
        );
    }

    #[test]
    fn resolve_route_labels_declarative_first_match_and_explicit_override() {
        use crate::config::HeaderRouteRule;

        let svc_routing = ServiceRoutingConfig {
            fallback_to_any: false,
            rules: vec![
                HeaderRouteRule {
                    header: "X-Canary".to_string(),
                    value: "true".to_string(),
                    match_labels: BTreeMap::from([
                        ("version".to_string(), "v2".to_string()),
                        ("env".to_string(), "canary".to_string()),
                    ]),
                },
                HeaderRouteRule {
                    header: "x-canary".to_string(),
                    value: "true".to_string(),
                    match_labels: BTreeMap::from([("version".to_string(), "v3".to_string())]),
                },
            ],
        };

        // 命中第一条规则（头名大小写不敏感）
        let mut h1 = HeaderMap::new();
        h1.insert("x-canary", HeaderValue::from_static("true"));
        let (labels1, fallback1) = resolve_route_labels(&h1, Some(&svc_routing));
        assert!(!fallback1);
        assert_eq!(
            labels1,
            BTreeMap::from([
                ("env".to_string(), "canary".to_string()),
                ("version".to_string(), "v2".to_string()),
            ])
        );

        // 显式请求头优先级高于声明式规则，覆写同名键并保留非冲突键
        let mut h2 = h1.clone();
        h2.insert(ROUTE_VERSION_HEADER, HeaderValue::from_static("v4"));
        let (labels2, fallback2) = resolve_route_labels(&h2, Some(&svc_routing));
        assert!(!fallback2);
        assert_eq!(
            labels2,
            BTreeMap::from([
                ("env".to_string(), "canary".to_string()),
                ("version".to_string(), "v4".to_string()),
            ])
        );
    }
}
