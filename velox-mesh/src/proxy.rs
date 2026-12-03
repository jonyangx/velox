//! 反向代理：`/proxy/{service}[/...]` → registry 健康实例（轮询负载均衡）。
//!
//! 探测模式（trace staining）：入口处以请求头判定进入探测分支，在转发前截断，
//! 由领域模块 [`crate::probe`] 完成四步链路模拟并返回报告；非探测请求走既有语义。

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::{probe, MeshState};

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("no healthy instance for service '{0}'")]
    NoInstance(String),
    #[error("upstream request failed: {0}")]
    Upstream(String),
}

impl IntoResponse for ProxyError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            ProxyError::NoInstance(_) => (StatusCode::NOT_FOUND, "no_healthy_instance"),
            ProxyError::Upstream(_) => (StatusCode::BAD_GATEWAY, "upstream_error"),
        };
        (
            status,
            Json(json!({ "code": code, "message": self.to_string() })),
        )
            .into_response()
    }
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

/// 入口：`/proxy/{service}`（无尾路径）。
#[allow(clippy::too_many_arguments)]
pub async fn proxy_root(
    State(state): State<Arc<MeshState>>,
    Path(service): Path<String>,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Result<Response, ProxyError> {
    forward(state, service, String::new(), method, headers, query, body).await
}

/// 入口：`/proxy/{service}/{*rest}`（带尾路径）。
#[allow(clippy::too_many_arguments)]
pub async fn proxy_rest(
    State(state): State<Arc<MeshState>>,
    Path((service, rest)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Result<Response, ProxyError> {
    forward(state, service, rest, method, headers, query, body).await
}

#[allow(clippy::too_many_arguments)]
async fn forward(
    state: Arc<MeshState>,
    service: String,
    rest: String,
    method: Method,
    headers: HeaderMap,
    query: Option<String>,
    body: Bytes,
) -> Result<Response, ProxyError> {
    // 探测分支（FR-1/FR-2）：在 pick() 之前分流、转发前截断——第 5 步（上游发送）
    // 在探测路径上不可达，上游请求数增量恒为 0（结构性保证）；探测恒 200 + JSON
    // 报告（Q4），不进 ProxyError 错误路径。请求体在此直接丢弃（不读不改不转发）。
    if is_probe_request(&headers) {
        let report = probe::run_probe(&state, &service, &rest, &method, &headers, query.as_deref());
        return Ok((StatusCode::OK, Json(report)).into_response());
    }

    let target = state
        .discovery
        .pick(&service)
        .ok_or_else(|| ProxyError::NoInstance(service.clone()))?;

    let url = build_target_url(&target.base_url(), &rest, query.as_deref());

    let mut upstream = state.http.request(method, &url);
    for (name, value) in &headers {
        if is_hop_by_hop(name) {
            continue;
        }
        upstream = upstream.header(name, value);
    }

    tracing::debug!(service = %service, target = %target.base_url(), "proxying request");
    let upstream_resp = upstream.body(body).send().await.map_err(|e| {
        tracing::warn!(
            service = %service,
            target = %target.base_url(),
            error = %e,
            "upstream request failed"
        );
        ProxyError::Upstream(e.to_string())
    })?;

    let status = upstream_resp.status();
    let mut builder = Response::builder().status(status);
    for (name, value) in upstream_resp.headers() {
        if is_hop_by_hop(name) {
            continue;
        }
        builder = builder.header(name, value);
    }
    let bytes = upstream_resp
        .bytes()
        .await
        .map_err(|e| ProxyError::Upstream(e.to_string()))?;
    builder
        .body(axum::body::Body::from(bytes))
        .map_err(|e| ProxyError::Upstream(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
