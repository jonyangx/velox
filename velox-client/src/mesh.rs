//! mesh 调用封装（FR-6/AC-6；语义规格 §6）：服务名 → URL 便捷调用 + 非 2xx 结构化错误。
//!
//! 默认 max_attempts=1（代理业务调用不自动重试，避免副作用重复）；
//! SDK 不实现负载均衡/熔断/编排（mesh 已承担）。

use bytes::Bytes;
use reqwest::header::HeaderMap;
use reqwest::Method;
use serde::de::DeserializeOwned;

use crate::error::VeloxError;
use crate::headers::InjectTarget;
use crate::http::HttpLayer;
use crate::settings::ClientSettings;
use std::sync::Arc;

/// mesh 调用请求（`path` 不含 `/proxy` 前缀，如 `"greeting"`）。
#[derive(Debug, Clone)]
pub struct MeshRequest {
    /// 目标服务名。
    pub service: String,
    /// HTTP 方法。
    pub method: Method,
    /// 相对路径（可空 = 仅 `/proxy/{service}`）。
    pub path: String,
    /// 显式请求头。
    pub headers: HeaderMap,
    /// 请求体。
    pub body: Option<Bytes>,
}

impl MeshRequest {
    /// 便捷构造（GET，无 body）。
    pub fn get(service: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            method: Method::GET,
            path: path.into(),
            headers: HeaderMap::new(),
            body: None,
        }
    }

    /// 便捷构造（POST + body）。
    pub fn post(service: impl Into<String>, path: impl Into<String>, body: Bytes) -> Self {
        Self {
            service: service.into(),
            method: Method::POST,
            path: path.into(),
            headers: crate::http::json_content_type(),
            body: Some(body),
        }
    }
}

/// mesh 调用响应（透传上游）。
#[derive(Debug, Clone)]
pub struct MeshResponse {
    /// 上游 HTTP 状态码。
    pub status: u16,
    /// 上游响应头。
    pub headers: HeaderMap,
    /// 上游响应体。
    pub body: Bytes,
}

impl MeshResponse {
    /// 按 JSON 解析上游响应体（2xx 语义；失败归 UnknownResponse 不崩溃）。
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, VeloxError> {
        serde_json::from_slice(&self.body).map_err(|e| VeloxError::UnknownResponse {
            status: Some(self.status),
            detail: format!("invalid JSON response: {e}"),
        })
    }

    /// 响应体文本。
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// URL 拼装（纯函数可测）：`{mesh}/proxy/{service}` +（path 非空时）`/{path}`。
pub fn mesh_url(endpoint: &str, service: &str, path: &str) -> String {
    let mut url = format!("{}/proxy/{}", endpoint.trim_end_matches('/'), service);
    if !path.is_empty() {
        if !path.starts_with('/') {
            url.push('/');
        }
        url.push_str(path);
    }
    url
}

/// 执行 mesh 调用（默认 1 次尝试；非 2xx 按语义规格 §2.4 解析）。
pub(crate) async fn invoke(
    http: Arc<HttpLayer>,
    settings: Arc<ClientSettings>,
    req: MeshRequest,
) -> Result<MeshResponse, VeloxError> {
    if req.service.trim().is_empty() {
        return Err(VeloxError::invalid("service", "must not be empty"));
    }
    let url = mesh_url(&settings.mesh_endpoint, &req.service, &req.path);
    let (status, headers, body) = http
        .send_raw(
            req.method,
            url,
            InjectTarget::Mesh,
            "mesh_invoke",
            req.headers,
            req.body.map(|b| b.to_vec()),
            &settings.retry_mesh,
            None,
        )
        .await?;
    if !status.is_success() {
        return Err(crate::http::normalize_error(status, &body[..]));
    }
    Ok(MeshResponse {
        status: status.as_u16(),
        headers,
        body,
    })
}
