//! h3 传输插件（RFC 9114 承载于 QUIC RFC 9000，KD-6；02-architecture §4.3.3）。
//!
//! 栈：`quinn::Endpoint`（client，UDP 任意本地端口）+ `h3`/`h3-quinn` 客户端；
//! ALPN=`h3`，TLS 1.3 为协议自身强制；信任锚 = `[plugins.h3] tls_ca_pem_path`（PEM，
//! 多证书按序加载）或空值默认 webpki-roots；上游 IP 直连 → `ServerName::IpAddress`。
//! 端点约定（v1 契约）：上游 h3 监听与 registry TCP 端口号相同的 UDP 端口。
//! 回退语义（AC-3）：仅连接建立期失败（握手超时/QUIC 连接错误）回退链内下一传输；
//! 请求字节已发出后的失败一律 `upstream_error`（禁止重放副作用）。
//! 失败负缓存（negcache）：按端点记录 60s（`H3_NEGCACHE_SECS`），缓存期内跳过 h3。
//! v1 边界（诚实标注）：无连接池、无会话恢复（0-RTT 受限）；入站不交付（AC-4）。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request, Response};
use tokio::sync::watch;

use crate::config::H3PluginConfig;
use crate::plugins::{PluginFactory, PluginKind, PluginMeta, PLUGIN_H3};
use crate::proxy::is_hop_by_hop;
use crate::stream::{FlowLimit, InflightGuard, TimeoutBody};

/// h3 建立失败负缓存时长（常量，v1 不可配，§4.3.3 文档化）。
pub(crate) const H3_NEGCACHE_SECS: u64 = 60;

pub(crate) static H3_META: PluginMeta = PluginMeta {
    name: PLUGIN_H3,
    protocol: "HTTP/3",
    spec_version: "RFC 9114 (QUIC RFC 9000)",
    kind: PluginKind::Transport,
};

type NegCache = Mutex<HashMap<(String, u16), Instant>>;

/// h3 插件实例：Endpoint 在 start 期构建（§5.1），negcache 按端点记录建立失败。
#[derive(Debug)]
pub struct H3Plugin {
    endpoint: OnceLock<quinn::Endpoint>,
    negcache: Arc<NegCache>,
    cfg: H3PluginConfig,
}

impl H3Plugin {
    pub fn endpoint(&self) -> Option<&quinn::Endpoint> {
        self.endpoint.get()
    }

    /// negcache 句柄（转发路径取用；与实例同生命周期）。
    pub fn negcache_handle(&self) -> Arc<NegCache> {
        Arc::clone(&self.negcache)
    }

    /// QUIC+TLS 握手上界（`[plugins.h3] handshake_timeout_secs`，默认 5s）。
    pub fn handshake_timeout(&self) -> Duration {
        Duration::from_secs(self.cfg.handshake_timeout_secs)
    }
}

pub(crate) fn factory() -> PluginFactory {
    PluginFactory {
        meta: H3_META,
        soft_deps: &[],
        // per-plugin 参数（握手超时/信任锚）在 build 期从配置读取（§4.8.1/§4.2.3）
        build: |cfg| {
            Ok(Arc::new(H3Plugin {
                endpoint: OnceLock::new(),
                negcache: Arc::new(Mutex::new(HashMap::new())),
                cfg: cfg.h3.clone(),
            }))
        },
    }
}

impl super::ProtocolPlugin for H3Plugin {
    fn meta(&self) -> &'static PluginMeta {
        &H3_META
    }

    /// start：构建 quinn Endpoint + rustls client config（失败 → Failed + plugin_start_failed，
    /// §4.9.1 典型：UDP bind 失败/TLS 配置错误）。
    fn start(&self) -> Result<(), String> {
        let endpoint = build_client_endpoint(&self.cfg)?;
        self.endpoint
            .set(endpoint)
            .map_err(|_| "h3 endpoint 重复构建".to_string())
    }

    /// 卸载：关闭 Endpoint（UDP socket 释放；在途连接由对端超时感知）。
    fn stop(&self) {
        if let Some(endpoint) = self.endpoint.get() {
            endpoint.close(0u32.into(), b"plugin unloaded");
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// 构建 quinn client endpoint（crypto 统一 ring 系，ADR 0006 D7）。
fn build_client_endpoint(cfg: &H3PluginConfig) -> Result<quinn::Endpoint, String> {
    // 进程默认 provider 安装（重复安装忽略 AlreadyInstalled）；reqwest rustls 同源 ring
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut roots = rustls::RootCertStore::empty();
    if cfg.tls_ca_pem_path.is_empty() {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    } else {
        let pem = std::fs::read(&cfg.tls_ca_pem_path)
            .map_err(|e| format!("信任锚 '{}' 读取失败：{e}", cfg.tls_ca_pem_path))?;
        let mut reader = std::io::BufReader::new(&pem[..]);
        let mut loaded = 0usize;
        for cert in rustls_pemfile::certs(&mut reader) {
            let cert = cert.map_err(|e| format!("信任锚 PEM 解析失败：{e}"))?;
            roots
                .add(cert)
                .map_err(|e| format!("信任锚入库失败：{e}"))?;
            loaded += 1;
        }
        if loaded == 0 {
            return Err(format!(
                "信任锚 '{}' 未解析出任何 PEM 证书",
                cfg.tls_ca_pem_path
            ));
        }
    }

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("TLS 1.3 配置不可用：{e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    // QUIC 要求 ALPN：RFC 9114 固定 "h3"
    let mut tls = tls;
    tls.alpn_protocols = vec![b"h3".to_vec()];

    let mut endpoint = quinn::Endpoint::client(
        "0.0.0.0:0"
            .parse::<SocketAddr>()
            .map_err(|e| format!("本地 UDP bind 地址非法：{e}"))?,
    )
    .map_err(|e| format!("quinn Endpoint 创建失败（UDP bind）：{e}"))?;
    // rustls config → QUIC 专用包装（quinn 0.11 接口）
    let quic_tls = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .map_err(|e| format!("rustls → QUIC TLS 配置转换失败：{e}"))?;
    endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(quic_tls)));
    Ok(endpoint)
}

/// h3 出站转发入参（proxy::forward 组装；endpoint/negcache 取自插件实例）。
pub(crate) struct H3SendParams {
    pub endpoint: quinn::Endpoint,
    pub negcache: Arc<NegCache>,
    pub handshake_timeout: Duration,
    pub host: String,
    pub port: u16,
    pub method: Method,
    pub url: String,
    /// hop-by-hop 已过滤的请求头
    pub headers: HeaderMap,
    pub body: Bytes,
    /// `Some(deadline)` = Normal 分类（响应头等待受总超时约束）；`None` = Streaming
    pub head_deadline: Option<Instant>,
    pub idle: Option<FlowLimit>,
    pub cancel: Option<watch::Receiver<bool>>,
    pub guards: Vec<InflightGuard>,
}

fn negcache_hit(negcache: &NegCache, key: &(String, u16)) -> bool {
    let mut map = negcache.lock().unwrap_or_else(|e| e.into_inner());
    match map.get(key) {
        Some(&at) if at > Instant::now() => true,
        Some(_) => {
            // 过期条目惰性清理（量级 = 上游端点数，§4.3.3）
            map.remove(key);
            false
        }
        None => false,
    }
}

fn negcache_insert(negcache: &NegCache, key: (String, u16)) {
    let mut map = negcache.lock().unwrap_or_else(|e| e.into_inner());
    map.insert(key, Instant::now() + Duration::from_secs(H3_NEGCACHE_SECS));
}

/// h3 出站转发：连接建立期失败 → `Establishment`（回退链内下一传输）；
/// 请求已发出后失败 → `Send`（禁止重放副作用，§4.3.3）。
pub(crate) async fn send(
    params: H3SendParams,
) -> Result<axum::response::Response, crate::proxy::TransportError> {
    let H3SendParams {
        endpoint,
        negcache,
        handshake_timeout,
        host,
        port,
        method,
        url,
        headers,
        body,
        head_deadline,
        idle,
        cancel,
        guards,
    } = params;

    let key = (host.clone(), port);
    if negcache_hit(&negcache, &key) {
        // 缓存期内跳过 h3 直接走链内下一传输（Establishment 语义触发回退）
        return Err(crate::proxy::TransportError::Establishment(format!(
            "h3 negcached ({host}:{port}，{H3_NEGCACHE_SECS}s 内跳过)"
        )));
    }

    // —— 连接建立期（Establishment：失败回退 + 负缓存）——
    let addr = resolve_addr(&host, port).await?;
    // quinn 内部完成 ServerName 转换（IP 字符串 → IpAddress SAN，测试证书须含 IP SAN，§6.2）
    let connecting = endpoint.connect(addr, &host).map_err(|e| {
        negcache_insert(&negcache, key.clone());
        crate::proxy::TransportError::Establishment(format!("h3 connect 发起失败：{e}"))
    })?;
    let quinn_conn = match tokio::time::timeout(handshake_timeout, connecting).await {
        Ok(Ok(conn)) => conn,
        Ok(Err(e)) => {
            negcache_insert(&negcache, key);
            return Err(crate::proxy::TransportError::Establishment(format!(
                "QUIC+TLS 握手失败：{e}"
            )));
        }
        Err(_elapsed) => {
            negcache_insert(&negcache, key);
            return Err(crate::proxy::TransportError::Establishment(format!(
                "QUIC+TLS 握手超时（{handshake_timeout:?}）"
            )));
        }
    };

    let (mut h3_conn, mut requester) = h3::client::new(h3_quinn::Connection::new(quinn_conn))
        .await
        .map_err(|e| {
            crate::proxy::TransportError::Establishment(format!("h3 连接建立失败：{e}"))
        })?;
    // h3 连接驱动任务：poll_close 至连接关闭（v1 无连接池，§4.3.3 诚实边界）
    tokio::spawn(async move {
        let drive = std::future::poll_fn(|cx| h3_conn.poll_close(cx));
        let err = drive.await;
        tracing::debug!(error = %err, "h3 connection closed");
    });

    // —— 请求发送期（Send：失败一律 upstream_error，禁止重放）——
    let mut builder = Request::builder().method(method).uri(url);
    for (name, value) in &headers {
        builder = builder.header(name, value);
    }
    let req = builder
        .body(())
        .map_err(|e| crate::proxy::TransportError::Send(e.to_string()))?;

    let mut stream = requester
        .send_request(req)
        .await
        .map_err(|e| crate::proxy::TransportError::Send(e.to_string()))?;
    if !body.is_empty() {
        stream
            .send_data(body)
            .await
            .map_err(|e| crate::proxy::TransportError::Send(e.to_string()))?;
    }
    stream
        .finish()
        .await
        .map_err(|e| crate::proxy::TransportError::Send(e.to_string()))?;

    let head_wait = async { stream.recv_response().await };
    let resp = match head_deadline {
        Some(at) => match tokio::time::timeout_at(at.into(), head_wait).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(e)) => return Err(crate::proxy::TransportError::Send(e.to_string())),
            Err(_elapsed) => {
                return Err(crate::proxy::TransportError::Send(
                    "h3 request deadline exceeded".to_string(),
                ));
            }
        },
        None => head_wait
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
    // 帧序列化：数据帧直到 EOF，再取 trailers（gRPC grpc-status 等，保真透传），最后 EOS。
    // unfold 驱动（stream 所有权随 state 轮转，免命名具体类型）；错误统一字符串化。
    // requester（SendRequest 句柄）随 state 延续到 body 消费完——提前 drop 会触发
    // 连接 shutdown（H3_NO_ERROR），中断在途流式读取。
    let frames = futures::stream::unfold(Some((requester, stream)), |state| async move {
        let (requester, mut stream) = state?;
        match stream.recv_data().await {
            Ok(Some(mut buf)) => {
                // impl Buf → Bytes（Bytes 背景下零拷贝）
                use bytes::Buf;
                let data = buf.copy_to_bytes(buf.remaining());
                Some((Ok(H3Chunk::Data(data)), Some((requester, stream))))
            }
            Ok(None) => match stream.recv_trailers().await {
                Ok(Some(trailers)) => {
                    Some((Ok(H3Chunk::Trailers(trailers)), Some((requester, stream))))
                }
                Ok(None) => None,
                Err(e) => Some((Err(e.to_string()), Some((requester, stream)))),
            },
            Err(e) => Some((Err(e.to_string()), Some((requester, stream)))),
        }
    });
    let body = TimeoutBody::new(H3Body::new(frames), idle, cancel, PLUGIN_H3, guards);
    builder
        .body(Body::new(body))
        .map_err(|e| crate::proxy::TransportError::Send(e.to_string()))
}

async fn resolve_addr(host: &str, port: u16) -> Result<SocketAddr, crate::proxy::TransportError> {
    if let Ok(addr) = host.parse::<SocketAddr>() {
        return Ok(addr);
    }
    tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| {
            crate::proxy::TransportError::Establishment(format!("h3 上游地址解析失败：{e}"))
        })?
        .next()
        .ok_or_else(|| {
            crate::proxy::TransportError::Establishment(format!(
                "h3 上游地址解析无结果：{host}:{port}"
            ))
        })
}

/// h3 帧序列（数据帧 / trailers 帧）：由 unfold 流产出，[`H3Body`] 转 `http_body::Frame`。
pub(crate) enum H3Chunk {
    Data(Bytes),
    Trailers(HeaderMap),
}

type FrameStream = Pin<Box<dyn futures::Stream<Item = Result<H3Chunk, String>> + Send>>;

/// h3 响应 body：帧流（数据帧 + trailers 帧，trailers 保真透传，§4.3.2）→ `http_body::Frame`。
pub(crate) struct H3Body {
    inner: FrameStream,
    done: bool,
}

impl H3Body {
    pub fn new(
        stream: impl futures::Stream<Item = Result<H3Chunk, String>> + Send + 'static,
    ) -> Self {
        Self {
            inner: Box::pin(stream),
            done: false,
        }
    }
}

impl http_body::Body for H3Body {
    type Data = Bytes;
    type Error = crate::stream::BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        match this.inner.as_mut().poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(H3Chunk::Data(data)))) => {
                Poll::Ready(Some(Ok(http_body::Frame::data(data))))
            }
            Poll::Ready(Some(Ok(H3Chunk::Trailers(trailers)))) => {
                Poll::Ready(Some(Ok(http_body::Frame::trailers(trailers))))
            }
            Poll::Ready(Some(Err(e))) => {
                this.done = true;
                Poll::Ready(Some(Err(e.into())))
            }
            Poll::Ready(None) => {
                this.done = true;
                Poll::Ready(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negcache_hit_and_lazy_expiry() {
        let cache: NegCache = Mutex::new(HashMap::new());
        let key = ("10.0.0.9".to_string(), 9000u16);
        assert!(!negcache_hit(&cache, &key), "空缓存不命中");
        negcache_insert(&cache, key.clone());
        assert!(negcache_hit(&cache, &key), "写入后命中");
        // 过期条目惰性清理：把时刻改到过去 → 未命中且条目被移除
        {
            let mut map = cache.lock().unwrap();
            map.insert(key.clone(), Instant::now() - Duration::from_secs(1));
        }
        assert!(!negcache_hit(&cache, &key), "过期即未命中");
        assert!(cache.lock().unwrap().is_empty(), "过期条目应被惰性移除");
    }

    #[test]
    fn metadata_constants_anchor() {
        assert_eq!(H3_META.name, "h3");
        assert_eq!(H3_META.protocol, "HTTP/3");
        assert_eq!(H3_META.spec_version, "RFC 9114 (QUIC RFC 9000)");
        assert_eq!(H3_NEGCACHE_SECS, 60);
    }

    #[tokio::test]
    async fn h3_body_serializes_data_and_trailers_frames() {
        use http_body_util::BodyExt;
        let mut trailers = HeaderMap::new();
        trailers.insert("grpc-status", "0".parse().unwrap());
        let chunks: Vec<Result<H3Chunk, String>> = vec![
            Ok(H3Chunk::Data(Bytes::from_static(b"chunk1"))),
            Ok(H3Chunk::Data(Bytes::from_static(b"chunk2"))),
            Ok(H3Chunk::Trailers(trailers)),
        ];
        let mut body = H3Body::new(futures::stream::iter(chunks));
        // http-body-util Frame future：await → Option<Result<Frame, BoxError>>
        let f1 = body.frame().await.unwrap().unwrap();
        assert_eq!(f1.into_data().unwrap().as_ref(), b"chunk1");
        let f2 = body.frame().await.unwrap().unwrap();
        assert_eq!(f2.into_data().unwrap().as_ref(), b"chunk2");
        let f3 = body.frame().await.unwrap().unwrap();
        assert_eq!(f3.into_trailers().unwrap().get("grpc-status").unwrap(), "0");
        assert!(body.frame().await.is_none(), "EOS 后不再产出帧");
    }
}
