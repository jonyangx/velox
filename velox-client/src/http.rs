//! 传输层（FR-7/FR-8 落地）：reqwest 封装——超时 / JSON 编解码 / 错误解析 / header 注入单一出口。
//!
//! 所有出站请求都经由 `HttpLayer`，保证注入点覆盖三类 target（AC-8②）；
//! 非 2xx 解析规则冻结（语义规格 §2.4）：velox 契约 → Api 含稳定 code，否则 UnknownResponse 保留状态码。

use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;

use crate::error::{classify_reqwest_error, VeloxError};
use crate::headers::{HeaderInjector, InjectContext, InjectTarget};
use crate::logging::ClientLogger;
use crate::retry::RetryPolicy;
use crate::settings::ClientSettings;

/// 服务端错误体（`{"code","message"}`）。
#[derive(Debug, serde::Deserialize)]
struct ApiErrorBody {
    code: Option<String>,
    message: Option<String>,
}

/// 传输层：reqwest 客户端 + 注入器 + logger。
pub(crate) struct HttpLayer {
    client: reqwest::Client,
    settings: Arc<ClientSettings>,
    injector: RwLock<Option<Arc<dyn HeaderInjector>>>,
    logger: RwLock<Option<Arc<dyn ClientLogger>>>,
}

impl HttpLayer {
    /// 构造传输层（常规请求超时取自设置）。
    pub(crate) fn new(settings: Arc<ClientSettings>) -> Result<Self, VeloxError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(settings.request_timeout_ms))
            .build()
            .map_err(|e| VeloxError::invalid("http_client", e.to_string()))?;
        Ok(Self {
            client,
            settings,
            injector: RwLock::new(None),
            logger: RwLock::new(None),
        })
    }

    /// 设置 header 注入器。
    pub(crate) fn set_injector(&self, injector: Arc<dyn HeaderInjector>) {
        if let Ok(mut slot) = self.injector.write() {
            *slot = Some(injector);
        }
    }

    /// 设置日志钩子。
    pub(crate) fn set_logger(&self, logger: Arc<dyn ClientLogger>) {
        if let Ok(mut slot) = self.logger.write() {
            *slot = Some(logger);
        }
    }

    /// 发出事件（无 logger 时静默）。
    pub(crate) fn emit(&self, event: crate::logging::ClientEvent, detail: &str) {
        if let Ok(slot) = self.logger.read() {
            if let Some(logger) = slot.as_ref() {
                logger.event(event, detail);
            }
        }
    }

    /// 构造出站请求（注入点单一出口：默认头 + 注入器 + 显式头）。
    #[allow(clippy::too_many_arguments)]
    fn build_request(
        &self,
        method: Method,
        url: &str,
        target: InjectTarget,
        operation: &'static str,
        explicit: Option<&HeaderMap>,
        body: Option<Vec<u8>>,
        timeout: Option<Duration>,
    ) -> Result<reqwest::RequestBuilder, VeloxError> {
        let mut headers = HeaderMap::new();
        for (name, value) in &self.settings.default_headers {
            let hname = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
                VeloxError::invalid("default_headers", format!("bad name '{name}'"))
            })?;
            let hval = HeaderValue::from_str(value).map_err(|_| {
                VeloxError::invalid("default_headers", format!("bad value for '{name}'"))
            })?;
            headers.insert(hname, hval);
        }
        if let Some(extra) = explicit {
            for (k, v) in extra {
                headers.insert(k.clone(), v.clone());
            }
        }
        if let Ok(slot) = self.injector.read() {
            if let Some(injector) = slot.as_ref() {
                let ctx = InjectContext { target, operation };
                injector.inject(&ctx, &mut headers);
            }
        }
        let mut builder = self.client.request(method, url).headers(headers);
        if let Some(ms) = timeout {
            builder = builder.timeout(ms);
        }
        if let Some(bytes) = body {
            builder = builder.body(bytes);
        }
        Ok(builder)
    }

    /// 通用执行器：发送 + 重试 + 错误归一，返回 (status, headers, body bytes)。
    #[allow(clippy::too_many_arguments)]
    async fn execute(
        &self,
        method: Method,
        url: String,
        target: InjectTarget,
        operation: &'static str,
        explicit: Option<HeaderMap>,
        body: Option<Vec<u8>>,
        policy: &RetryPolicy,
        timeout: Option<Duration>,
    ) -> Result<(StatusCode, HeaderMap, bytes::Bytes), VeloxError> {
        let mut attempt: u32 = 1;
        loop {
            let builder = self.build_request(
                method.clone(),
                &url,
                target,
                operation,
                explicit.as_ref(),
                body.clone(),
                timeout,
            )?;
            let result = match builder.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    let headers = resp.headers().clone();
                    match resp.bytes().await {
                        Ok(bytes) => Ok((status, headers, bytes)),
                        Err(e) => Err(VeloxError::Transport {
                            kind: classify_reqwest_error(&e),
                            endpoint: url.clone(),
                        }),
                    }
                }
                Err(e) => Err(VeloxError::Transport {
                    kind: classify_reqwest_error(&e),
                    endpoint: url.clone(),
                }),
            };
            match result {
                Ok((status, headers, bytes)) if status.is_success() => {
                    return Ok((status, headers, bytes));
                }
                Ok((status, headers, bytes)) => {
                    // 非 2xx：velox 契约错误中可重试类别（429/5xx）在传输层消化；
                    // 不可重试或次数用尽时原样返回 Ok payload，由调用方归一（mesh 需保留原文）。
                    let err = normalize_error(status, &bytes);
                    if attempt >= policy.max_attempts.max(1) || !err.is_retryable() {
                        return Ok((status, headers, bytes));
                    }
                    tokio::time::sleep(Duration::from_millis(policy.delay_ms(attempt))).await;
                    attempt += 1;
                }
                Err(err) => {
                    if attempt >= policy.max_attempts.max(1) || !err.is_retryable() {
                        return Err(err);
                    }
                    tokio::time::sleep(Duration::from_millis(policy.delay_ms(attempt))).await;
                    attempt += 1;
                }
            }
        }
    }

    /// 发送并解析 JSON 响应（2xx）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn send_json<T: DeserializeOwned>(
        &self,
        method: Method,
        url: String,
        target: InjectTarget,
        operation: &'static str,
        body: Option<serde_json::Value>,
        policy: &RetryPolicy,
        timeout: Option<Duration>,
    ) -> Result<T, VeloxError> {
        let raw_body = match body {
            Some(v) => Some(
                serde_json::to_vec(&v)
                    .map_err(|e| VeloxError::invalid("request_body", e.to_string()))?,
            ),
            None => None,
        };
        // JSON 请求体必须带 content-type（真实 registry 的 axum Json 提取器按 content-type 判定，
        // 缺失会 415 UnknownResponse——mock 不校验故单测不能暴露此缺陷）。
        let explicit = if raw_body.is_some() {
            Some(json_content_type())
        } else {
            None
        };
        let (status, _headers, bytes) = self
            .execute(
                method, url, target, operation, explicit, raw_body, policy, timeout,
            )
            .await?;
        if !status.is_success() {
            return Err(normalize_error(status, &bytes));
        }
        serde_json::from_slice(&bytes).map_err(|e| VeloxError::UnknownResponse {
            status: Some(status.as_u16()),
            detail: format!("invalid JSON response: {e}"),
        })
    }

    /// 发送并断言成功（`{"ok":true}` 类响应，body 解析失败忽略）。
    pub(crate) async fn send_ok(
        &self,
        method: Method,
        url: String,
        target: InjectTarget,
        operation: &'static str,
        policy: &RetryPolicy,
    ) -> Result<(), VeloxError> {
        let (status, _headers, bytes) = self
            .execute(method, url, target, operation, None, None, policy, None)
            .await?;
        if !status.is_success() {
            return Err(normalize_error(status, &bytes));
        }
        Ok(())
    }

    /// 发送并返回原始响应（mesh 透传用）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn send_raw(
        &self,
        method: Method,
        url: String,
        target: InjectTarget,
        operation: &'static str,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
        policy: &RetryPolicy,
        timeout: Option<Duration>,
    ) -> Result<(StatusCode, HeaderMap, bytes::Bytes), VeloxError> {
        self.execute(
            method,
            url,
            target,
            operation,
            Some(headers),
            body,
            policy,
            timeout,
        )
        .await
    }
}

/// 状态码与 body 归一为错误（语义规格 §2.4 冻结）：
/// `{"code","message"}` JSON → Api 透传稳定 code；否则 UnknownResponse 保留状态码。
pub(crate) fn normalize_error(status: StatusCode, body: &[u8]) -> VeloxError {
    let text = String::from_utf8_lossy(body);
    if let Ok(parsed) = serde_json::from_str::<ApiErrorBody>(&text) {
        if let Some(code) = parsed.code {
            return VeloxError::Api {
                code,
                message: parsed.message.unwrap_or_default(),
                status: status.as_u16(),
            };
        }
    }
    VeloxError::UnknownResponse {
        status: Some(status.as_u16()),
        detail: text.chars().take(256).collect(),
    }
}

/// 供外部构造 JSON content-type 头的便捷函数（mesh 调用）。
pub(crate) fn json_content_type() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers
}
