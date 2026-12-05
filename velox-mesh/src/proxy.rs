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

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::plugins::{RequestCtx, Transport};
use crate::probe;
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
}

impl IntoResponse for ProxyError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            ProxyError::NoInstance(_) => (StatusCode::NOT_FOUND, "no_healthy_instance"),
            ProxyError::Upstream(_) => (StatusCode::BAD_GATEWAY, "upstream_error"),
            ProxyError::ProtocolDisabled(_) => {
                (StatusCode::SERVICE_UNAVAILABLE, "protocol_disabled")
            }
            ProxyError::TransportUnavailable(_) => {
                (StatusCode::SERVICE_UNAVAILABLE, "transport_unavailable")
            }
            ProxyError::PluginFailed(_) => (StatusCode::SERVICE_UNAVAILABLE, "plugin_failed"),
        };
        (
            status,
            Json(json!({ "code": code, "message": self.to_string() })),
        )
            .into_response()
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

/// 入口：`/proxy/{service}`（无尾路径）。
#[allow(clippy::too_many_arguments)]
pub async fn proxy_root(
    State(rt): State<Arc<MeshRuntime>>,
    Path(service): Path<String>,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Result<Response, ProxyError> {
    forward(rt, service, String::new(), method, headers, query, body).await
}

/// 入口：`/proxy/{service}/{*rest}`（带尾路径）。
#[allow(clippy::too_many_arguments)]
pub async fn proxy_rest(
    State(rt): State<Arc<MeshRuntime>>,
    Path((service, rest)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Result<Response, ProxyError> {
    forward(rt, service, rest, method, headers, query, body).await
}

#[allow(clippy::too_many_arguments)]
async fn forward(
    rt: Arc<MeshRuntime>,
    service: String,
    rest: String,
    method: Method,
    headers: HeaderMap,
    query: Option<String>,
    body: Bytes,
) -> Result<Response, ProxyError> {
    let plugins = Arc::clone(&rt.plugins);
    let path = normalized_forward_path(&rest);
    let ctx = RequestCtx {
        method: &method,
        headers: &headers,
        path: &path,
    };

    // ① 形态守卫（§4.4.3/KD-7）：命中未启用/Draining 插件 → 503 protocol_disabled；
    //    failed 插件命中 → 503 plugin_failed；classify panic → Failed + plugin_failed
    let form_hits = plugins.check_forms_and_collect(&ctx)?;

    // ② 请求分类（D-4）：发送通道与超时口径（Normal=总超时 / Streaming=空闲超时）
    let class = classify_request(&method, &headers);

    // ③ 出站链解析（§4.3.4）：空链 → 503 transport_unavailable
    let plan = plugins.resolve_outbound(class)?;

    // ④ 探测分流（D-5）：仅链 == [h1] 时拦截（001 分支原样，probe.rs 零改动；
    //    在 pick() 之前分流、转发前截断——上游请求数增量恒为 0，结构性保证）；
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

    // ⑤ pick（语义不变）→ 逐传输尝试（仅 h3 建立期失败回退）→ 流式回吐
    let target = rt
        .mesh
        .discovery
        .pick(&service)
        .ok_or_else(|| ProxyError::NoInstance(service.clone()))?;

    let url = build_target_url(&target.base_url(), &rest, query.as_deref());
    let filtered_headers = filter_request_headers(&headers);

    // 应用插件在途 guard（a2a-card 命中等）：覆盖整个转发请求（跨回退尝试连续，
    // fork 出等价句柄附着各次尝试的 body，drain 收敛依据 §4.9.3）
    let app_guards: Vec<InflightGuard> = form_hits
        .iter()
        .filter_map(|name| plugins.acquire_inflight(name))
        .collect();

    tracing::debug!(service = %service, target = %target.base_url(), chain = ?plan.chain(), class = ?class, "proxying request");

    for transport in plan.chain().iter().copied() {
        let Some(tguard) = plugins.acquire_inflight(transport.as_str()) else {
            continue;
        };
        let mut guards: Vec<InflightGuard> = app_guards.iter().map(InflightGuard::fork).collect();
        guards.push(tguard);
        let cancel = plugins.cancel_receiver(transport.as_str());

        let handle = tokio::spawn(dispatch_send(DispatchParams {
            rt: Arc::clone(&rt),
            transport,
            target_host: target.address.clone(),
            target_port: target.port,
            method: method.clone(),
            url: url.clone(),
            headers: filtered_headers.clone(),
            body: body.clone(),
            class,
            cancel,
            guards,
        }));

        match handle.await {
            Ok(Ok(resp)) => return Ok(resp),
            Ok(Err(TransportError::Establishment(reason))) if transport.is_h3() => {
                // 仅 h3 连接建立期失败回退链内下一传输（§4.3.3；negcache 已在传输侧落）
                tracing::warn!(
                    transport = transport.as_str(),
                    target = %target.base_url(),
                    reason = %reason,
                    "h3 establishment failed, falling back to next transport"
                );
                continue;
            }
            Ok(Err(e)) => {
                return Err(ProxyError::Upstream(e.to_string()));
            }
            // 任务边界 panic 隔离（§4.10.1）：传输插件置 Failed + 本请求 plugin_failed，
            // 进程不退出，核心转发与其他协议不受影响（AC-10 前半）
            Err(join_err) if join_err.is_panic() => {
                let reason = format!("传输 {} 转发任务 panic：{join_err}", transport.as_str());
                tracing::error!(transport = transport.as_str(), reason = %reason, "plugin_failed");
                plugins.mark_failed(transport.as_str(), reason.clone());
                return Err(ProxyError::PluginFailed(reason));
            }
            Err(_) => {
                return Err(ProxyError::Upstream(format!(
                    "传输 {} 转发任务被取消",
                    transport.as_str()
                )));
            }
        }
    }
    Err(ProxyError::TransportUnavailable(format!(
        "服务 '{service}' 出站链内无可用传输（h3 建立失败且无其余传输）"
    )))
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
                RequestClass::Normal => None, // client 级总超时已封顶
                RequestClass::Streaming => Some(FlowLimit::Idle(rt.stream_idle_timeout)),
            };
            crate::plugins::h1::send(crate::plugins::h1::H1SendParams {
                client,
                method,
                url,
                headers,
                body,
                idle,
                cancel,
                guards,
            })
            .await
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
            let deadline = match class {
                RequestClass::Normal => Some(std::time::Instant::now() + rt.request_timeout),
                RequestClass::Streaming => None,
            };
            let idle = match class {
                RequestClass::Normal => Some(FlowLimit::Deadline(
                    std::time::Instant::now() + rt.request_timeout,
                )),
                RequestClass::Streaming => Some(FlowLimit::Idle(rt.stream_idle_timeout)),
            };
            crate::plugins::h2::send(crate::plugins::h2::H2SendParams {
                client,
                method,
                url,
                headers,
                body,
                deadline,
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
            let idle = match class {
                RequestClass::Normal => Some(FlowLimit::Deadline(
                    std::time::Instant::now() + rt.request_timeout,
                )),
                RequestClass::Streaming => Some(FlowLimit::Idle(rt.stream_idle_timeout)),
            };
            crate::plugins::h3::send(crate::plugins::h3::H3SendParams {
                endpoint,
                negcache: h3.negcache_handle(),
                handshake_timeout: h3.handshake_timeout(),
                host: target_host,
                port: target_port,
                method,
                url,
                headers,
                body,
                head_deadline: match class {
                    RequestClass::Normal => Some(std::time::Instant::now() + rt.request_timeout),
                    RequestClass::Streaming => None,
                },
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
    use crate::plugins::{builtin_factories, OutboundPlan, PluginRegistry};
    use axum::http::HeaderValue;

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
}
