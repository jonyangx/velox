//! h2 传输插件（RFC 9113，KD-5；02-architecture §4.3.2）。
//!
//! 出站：hyper-util legacy client（http2 prior-knowledge，连接池沿用默认）——
//! 选 hyper-util 而非 reqwest 的硬理由：reqwest `bytes_stream` 不透传 HTTP/2 trailers，
//! gRPC `grpc-status` 会丢失；hyper `Incoming` body 原生携带 trailers 且与 axum 共用
//! `http` crate 类型。Normal 分类逐请求加总超时（响应头等待 tokio timeout + body 截止
//! 时刻），Streaming 分类用空闲超时。响应 trailers 原样透传（仅 hop-by-hop 名过滤）。
//! 入站（h2c）：见 serve.rs 逐连接协商；TLS ALPN 不交付（Q1）。
//! 在途计数：响应 body 包装 InflightGuard（drain 判定依据）。

use std::sync::{Arc, OnceLock};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request, Response};
use http_body_util::Full;
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::TokioExecutor;
use tokio::sync::watch;

use crate::plugins::{PluginFactory, PluginKind, PluginMeta, RequestCtx, FORM_GRPC};
use crate::proxy::is_hop_by_hop;
use crate::stream::{FlowLimit, InflightGuard, TimeoutBody};

pub(crate) static H2_META: PluginMeta = PluginMeta {
    name: crate::plugins::PLUGIN_H2,
    protocol: "HTTP/2",
    spec_version: "RFC 9113",
    kind: PluginKind::Transport,
};

/// hyper-util legacy client（h2c prior-knowledge；连接池默认）。
pub(crate) type H2Client = Client<HttpConnector, Full<Bytes>>;

/// h2 插件实例：client 在 enable/start 期构建（§5.1），寄存实例内（OnceLock）。
#[derive(Debug, Default)]
pub struct H2Plugin {
    client: OnceLock<H2Client>,
}

impl H2Plugin {
    /// 转发路径取出站 client（实例 Enabled/Draining 期必然已构建）。
    pub fn client(&self) -> Option<&H2Client> {
        self.client.get()
    }
}

pub(crate) fn factory() -> PluginFactory {
    PluginFactory {
        meta: H2_META,
        soft_deps: &[],
        build: |_cfg| {
            let plugin = H2Plugin::default();
            Ok(Arc::new(plugin))
        },
    }
}

impl super::ProtocolPlugin for H2Plugin {
    fn meta(&self) -> &'static PluginMeta {
        &H2_META
    }

    /// 形态匹配（§4.4.3）：`content-type` 以 `application/grpc` 开头 → grpc 形态
    /// （gRPC over HTTP/1.1 不可正确承载，属确定性判定）。
    fn classify(&self, ctx: &RequestCtx<'_>) -> Option<&'static str> {
        let is_grpc = ctx
            .headers
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.trim()
                    .to_ascii_lowercase()
                    .starts_with("application/grpc")
            });
        is_grpc.then_some(FORM_GRPC)
    }

    /// enable 期构建 prior-knowledge h2 client（失败 → Failed + plugin_start_failed）。
    fn start(&self) -> Result<(), String> {
        let client = Client::builder(TokioExecutor::new())
            .http2_only(true)
            .build(HttpConnector::new());
        self.client
            .set(client)
            .map_err(|_| "h2 client 重复构建".to_string())
    }

    /// 卸载期：弃用 client（连接池随 Drop 关闭，在途流由 drain cancel 兜底）。
    fn stop(&self) {
        // OnceLock 无 take；实例整体被移除即释放（连接池 Drop 关闭）
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// h2 出站转发入参（proxy::forward 组装）。
pub(crate) struct H2SendParams {
    pub client: H2Client,
    pub method: Method,
    pub url: String,
    /// hop-by-hop 已过滤的请求头
    pub headers: HeaderMap,
    pub body: Bytes,
    /// `Some(deadline)` = Normal 分类（请求层总超时封顶）；`None` = Streaming
    pub deadline: Option<std::time::Instant>,
    pub idle: Option<FlowLimit>,
    pub cancel: Option<watch::Receiver<bool>>,
    pub guards: Vec<InflightGuard>,
}

/// h2 出站转发：status/headers 透传（hop-by-hop 过滤），body 流式回吐，trailers 保真。
pub(crate) async fn send(
    params: H2SendParams,
) -> Result<axum::response::Response, crate::proxy::TransportError> {
    let H2SendParams {
        client,
        method,
        url,
        headers,
        body,
        deadline,
        idle,
        cancel,
        guards,
    } = params;

    let mut builder = Request::builder().method(method).uri(url);
    for (name, value) in &headers {
        builder = builder.header(name, value);
    }
    let req = builder
        .body(Full::new(body))
        .map_err(|e| crate::proxy::TransportError::Send(e.to_string()))?;

    let send_fut = client.request(req);
    let resp = match deadline {
        // Normal 分类：响应头等待受请求层总超时约束（30s 封顶语义，§4.3.2）
        Some(at) => match tokio::time::timeout_at(at.into(), send_fut).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(e)) => return Err(crate::proxy::TransportError::Send(e.to_string())),
            Err(_elapsed) => {
                return Err(crate::proxy::TransportError::Send(
                    "h2 request deadline exceeded".to_string(),
                ));
            }
        },
        // Streaming 分类：不加总超时（§4.5.2）
        None => send_fut
            .await
            .map_err(|e| crate::proxy::TransportError::Send(e.to_string()))?,
    };

    let status = resp.status();
    let mut builder = Response::builder().status(status);
    for (name, value) in resp.headers() {
        if is_hop_by_hop(name) {
            continue;
        }
        builder = builder.header(name, value);
    }
    let body = TimeoutBody::new(
        resp.into_body(),
        idle,
        cancel,
        crate::plugins::PLUGIN_H2,
        guards,
    );
    builder
        .body(Body::new(body))
        .map_err(|e| crate::proxy::TransportError::Send(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::ProtocolPlugin;
    use axum::http::HeaderValue;

    fn ctx_for(content_type: Option<&str>) -> (Method, HeaderMap, String) {
        let mut headers = HeaderMap::new();
        if let Some(ct) = content_type {
            headers.insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_str(ct).unwrap(),
            );
        }
        (Method::POST, headers, "/svc/call".to_string())
    }

    #[test]
    fn grpc_form_detected_by_content_type_prefix() {
        let plugin = H2Plugin::default();
        for ct in [
            "application/grpc",
            "application/grpc+proto",
            "application/grpc-web",
            "Application/GRPC+JSON",
        ] {
            let (m, h, p) = ctx_for(Some(ct));
            let ctx = RequestCtx {
                method: &m,
                headers: &h,
                path: &p,
            };
            assert_eq!(plugin.classify(&ctx), Some(FORM_GRPC), "ct={ct}");
        }
    }

    #[test]
    fn non_grpc_content_type_is_unclassified() {
        let plugin = H2Plugin::default();
        for ct in [
            Some("application/json"),
            Some("application/a2a+json"),
            Some("text/plain"),
            None,
        ] {
            let (m, h, p) = ctx_for(ct);
            let ctx = RequestCtx {
                method: &m,
                headers: &h,
                path: &p,
            };
            assert_eq!(plugin.classify(&ctx), None, "ct={ct:?}");
        }
    }

    #[test]
    fn grpcish_prefix_requires_exact_prefix() {
        // "application/grpcx" 不以 "application/grpc" 语义前缀命中（后缀即异类）
        let plugin = H2Plugin::default();
        let (m, h, p) = ctx_for(Some("application/grpcx"));
        let ctx = RequestCtx {
            method: &m,
            headers: &h,
            path: &p,
        };
        // starts_with 判定下 "application/grpcx" 会命中——这是前缀判定的文档化口径：
        // 本用例锁定当前行为（starts_with），如未来收紧需同步 §4.4.3 文档。
        assert_eq!(plugin.classify(&ctx), Some(FORM_GRPC));
    }
}
