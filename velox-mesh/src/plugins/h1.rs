//! 内置 h1 传输插件（第一个内置插件，KD-3；02-architecture §4.3.1）。
//!
//! 出站：Normal 走 `MeshState.http`（legacy client，既有语义逐字节保留）；
//! Streaming 走 `MeshState.http_stream`（无总超时）+ 空闲超时回吐（D-4）。
//! 入站：h1 终结由核心监听层承载（serve.rs），不随本插件停用变化（§4.2.5 文档化口径）；
//! 停用仅意味着不再选作出站传输（无其他可用传输时 Normal 请求得
//! `transport_unavailable`，运维显式风险）。

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Response};
use futures::TryStreamExt;
use tokio::sync::watch;

use crate::plugins::{PluginFactory, PluginKind, PluginMeta, Transport};
use crate::proxy::is_hop_by_hop;
use crate::stream::{FlowLimit, TimeoutStream};

pub(crate) static H1_META: PluginMeta = PluginMeta {
    name: crate::plugins::PLUGIN_H1,
    protocol: "HTTP/1.1",
    spec_version: "RFC 9110/9112",
    kind: PluginKind::Transport,
};

/// h1 插件实例（无自有资源：出站 client 挂 `MeshState`，zero-regression 保留）。
#[derive(Debug, Default)]
pub struct H1Plugin;

pub(crate) fn factory() -> PluginFactory {
    PluginFactory {
        meta: H1_META,
        soft_deps: &[],
        build: |_cfg| Ok(Arc::new(H1Plugin)),
    }
}

impl super::ProtocolPlugin for H1Plugin {
    fn meta(&self) -> &'static PluginMeta {
        &H1_META
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// h1 出站转发入参（由 proxy::forward 组装；client 按分类二选一）。
pub(crate) struct H1SendParams {
    pub client: reqwest::Client,
    pub method: Method,
    pub url: String,
    /// hop-by-hop 已过滤的请求头
    pub headers: HeaderMap,
    pub body: Bytes,
    /// `Some` = Streaming 分类（空闲超时口径）；`None` = Normal（client 级总超时封顶）
    pub idle: Option<FlowLimit>,
    pub cancel: Option<watch::Receiver<bool>>,
    pub guards: Vec<crate::stream::InflightGuard>,
}

/// h1 出站转发：响应一律流式回吐（NFR-1，废除 bytes() 全量缓冲）。
pub(crate) async fn send(
    params: H1SendParams,
) -> Result<axum::response::Response, crate::proxy::TransportError> {
    let H1SendParams {
        client,
        method,
        url,
        headers,
        body,
        idle,
        cancel,
        guards,
    } = params;

    let mut upstream = client.request(method, &url);
    for (name, value) in &headers {
        upstream = upstream.header(name, value);
    }
    let resp = upstream
        .body(body)
        .send()
        .await
        .map_err(|e| crate::proxy::TransportError::Send(e.to_string()))?;

    let status = resp.status();
    let mut builder = Response::builder().status(status);
    for (name, value) in resp.headers() {
        if is_hop_by_hop(name) {
            continue;
        }
        builder = builder.header(name, value);
    }
    let stream = resp
        .bytes_stream()
        .map_err(|e| -> crate::stream::BoxError { Box::new(e) });
    let wrapped = TimeoutStream::new(stream, idle, cancel, Transport::H1.as_str(), guards);
    builder
        .body(Body::from_stream(wrapped))
        .map_err(|e| crate::proxy::TransportError::Send(e.to_string()))
}
