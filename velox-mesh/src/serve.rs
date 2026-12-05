//! 数据面入站逐连接协商（KD-5；02-architecture §4.6）。
//!
//! `:8100` 从 `axum::serve` 替换为逐连接 accept 循环：peek 前 24 字节判定 h2
//! preface（`PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n`）——
//! - preface 命中且 h2 插件 Enabled → hyper-util auto builder（http1+http2）服务该连接；
//! - preface 命中但 h2 未启用 → 直接写 503 `protocol_disabled` 稳定 JSON 并关闭
//!   （h2 preface 对 http1 解析器只产生非契约 400，这里主动给出稳定 code，AC-10 口径）；
//! - 非 preface → auto builder（实际 http1，等价 axum::serve 内部行为，h1 零回归）。
//!
//! 管理面 `:8101` 不动（保持 axum::serve + h1）。逐连接协商使 h2 插件运行时停用
//! 即刻对**新**入站 h2 连接生效，存量 h2 连接走 drain（§4.9.3）。
//! TLS ALPN h2 不交付（Q1）：明文端口收到 TLS 握手字节时连接层立即协议错误关闭
//! （无法解析为 HTTP，不可能产出 JSON 错误体），错误日志 `tls_on_plaintext_port`。

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use hyper_util::service::TowerToHyperService;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tower::Service;
use tower::ServiceExt;

use crate::{api, MeshRuntime};

/// h2 客户端 preface（RFC 9114/9113：24 字节固定序列）。
const H2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// preface 探测短超时（防慢连占住连接；超时按 h1 处理，行为等价既有 serve）。
const PEEK_TIMEOUT: Duration = Duration::from_secs(5);

/// 数据面 accept 循环：shutdown 信号优雅退出（停止 accept；存量连接排空）。
pub async fn serve_inbound(
    listener: TcpListener,
    rt: Arc<MeshRuntime>,
    mut shutdown: watch::Receiver<bool>,
) {
    let router = api::plugin_inbound_router(Arc::clone(&rt));
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                tracing::info!("数据面 accept 循环收到关停信号，退出");
                return;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((tcp, _addr)) => {
                        tokio::spawn(handle_conn(
                            tcp,
                            Arc::clone(&rt),
                            router.clone(),
                            shutdown.clone(),
                        ));
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "数据面 accept 失败，继续");
                    }
                }
            }
        }
    }
}

/// axum Router → hyper `Service<Request<Incoming>>` 适配：
/// `Incoming` body 映射为 axum `Body`（axum 0.8 与 hyper-util 同源 `http` 类型）。
#[derive(Clone)]
struct AxumService {
    router: Router,
}

impl Service<axum::http::Request<hyper::body::Incoming>> for AxumService {
    type Response = axum::response::Response;
    type Error = std::convert::Infallible;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;

    fn poll_ready(
        &mut self,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: axum::http::Request<hyper::body::Incoming>) -> Self::Future {
        let fut = self.router.clone().oneshot(req.map(axum::body::Body::new));
        Box::pin(fut)
    }
}

async fn handle_conn(
    tcp: TcpStream,
    rt: Arc<MeshRuntime>,
    router: Router,
    mut shutdown: watch::Receiver<bool>,
) {
    // 1) peek 前 24 字节（MSG_PEEK 不消费，hyper 随后读连接时数据仍在）
    let is_h2 = peek_is_h2(&tcp).await;

    // 2) preface 命中且 h2 未启用 → 稳定错误 + 关闭（AC-10 口径）
    if is_h2 && !rt.plugins.h2_inbound_allowed() {
        let _ = write_h2_disabled_response(tcp).await;
        return;
    }

    // 3) auto builder 服务连接：preface 命中 → h2c；否则 http1（等价 axum::serve）
    let service = TowerToHyperService::new(AxumService { router });
    let builder = auto::Builder::new(TokioExecutor::new());
    let conn = builder.serve_connection_with_upgrades(TokioIo::new(tcp), service);
    tokio::pin!(conn);
    tokio::select! {
        _ = &mut conn => {}
        _ = shutdown.changed() => {
            conn.as_mut().graceful_shutdown();
            let _ = conn.await;
        }
    }
}

/// h2 preface 探测：短超时防慢连；peek 失败/超时按 h1 处理（等价既有 serve 行为）。
async fn peek_is_h2(tcp: &TcpStream) -> bool {
    let mut buf = [0u8; 24];
    match tokio::time::timeout(PEEK_TIMEOUT, tcp.peek(&mut buf)).await {
        Ok(Ok(n)) if n >= 24 => buf == *H2_PREFACE,
        // n < 24：短报文不可能是合法 h2 preface（非法/探测字节按 h1 解析路径走，
        // 解析失败由连接层协议错误关闭——「不挂死、不静默降级」口径不变）
        Ok(Ok(_)) => false,
        // peek 出错常见于 TLS 握手字节（ClientHello 非法 HTTP）→ 交给 http1 解析器
        // 立即失败关闭（tls_on_plaintext_port 口径），此处照 h1 分支继续
        Ok(Err(e)) => {
            tracing::debug!(error = %e, "tcp peek 失败，按 h1 解析路径处理");
            false
        }
        Err(_timeout) => false,
    }
}

/// h2 未启用时对 preface 连接回稳定 JSON 错误（HTTP/1.1 编码；h2 客户端可读）。
async fn write_h2_disabled_response(mut tcp: TcpStream) -> std::io::Result<()> {
    tracing::info!("h2 preface 命中但 h2 插件未启用：返回 protocol_disabled 并关闭");
    let body = json!({
        "code": "protocol_disabled",
        "message": "h2 inbound not enabled",
    })
    .to_string();
    let resp = format!(
        "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    tcp.write_all(resp.as_bytes()).await?;
    tcp.flush().await
}
