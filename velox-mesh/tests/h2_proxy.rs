//! h2 出站转发集成测试（02-architecture §6.2；AC-2）。
//!
//! 假 h2c 上游（hyper-util auto builder，真实 TCP）：h2c prior-knowledge 转发成功；
//! **SSE 不断流判据量化**：上游发 10 事件 × 100ms 间隔，断言客户端首事件到达
//! < 400ms（排除全量缓冲，旧实现下该断言必失败=改造有效性证明）且事件计数完整=10；
//! gRPC trailers 透传（假 grpc 响应带 grpc-status trailer，客户端侧可见）。

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode};
use common::{get, plugin_router, runtime_with_instances, send_body};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;
use tower::{Service, ServiceExt};

/// SSE 上游行为参数。
const SSE_EVENTS: usize = 10;
const SSE_INTERVAL_MS: u64 = 100;

/// 假 h2c 上游：hyper-util auto builder（h1+h2）逐连接服务。
/// 路由：
/// - `/sse`：SSE 流（10 事件 × 100ms）；
/// - `/grpc`：响应带 grpc-status trailer；
/// - `/echo`：echo 请求头中的 `x-upstream-seen` + body。
async fn h2c_fake_upstream() -> (String, u16, Arc<std::sync::atomic::AtomicUsize>) {
    let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter_for_conn = Arc::clone(&counter);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let counter = Arc::clone(&counter_for_conn);
            tokio::spawn(async move {
                let svc = TowerToHyperService::new(UpstreamService { counter });
                let builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
                let conn = builder.serve_connection_with_upgrades(TokioIo::new(tcp), svc);
                tokio::pin!(conn);
                let _ = conn.await;
            });
        }
    });
    ("127.0.0.1".to_string(), addr.port(), counter)
}

/// 上游路由服务（Service<Request<Incoming>>）。
#[derive(Clone)]
struct UpstreamService {
    counter: Arc<std::sync::atomic::AtomicUsize>,
}

impl Service<Request<Incoming>> for UpstreamService {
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

    fn call(&mut self, req: Request<Incoming>) -> Self::Future {
        let counter = Arc::clone(&self.counter);
        Box::pin(async move {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (parts, body) = req.into_parts();
            let path = parts.uri.path().to_string();
            drop(body); // 上游仅需请求头与路径，不消费 body
            let resp = match path.as_str() {
                "/sse" => sse_response(),
                "/grpc" => grpc_trailer_response(),
                _ => echo_response(&parts.headers),
            };
            Ok(resp)
        })
    }
}

/// SSE 响应：10 事件 × 100ms（event id + data 行）。
fn sse_response() -> axum::response::Response {
    let body = Body::from_stream(async_stream_events());
    sse_response_builder(body)
}

fn sse_response_builder(body: Body) -> axum::response::Response {
    axum::http::Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .body(body)
        .unwrap()
}

/// 逐事件异步流：futures stream（真实 100ms 间隔，非预生成）。
fn async_stream_events(
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    let total = SSE_EVENTS;
    futures::stream::unfold(0usize, move |i| async move {
        if i >= total {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(SSE_INTERVAL_MS)).await;
        let chunk = Bytes::from(format!("event: tick\ndata: {{\"i\":{i}}}\n\n"));
        Some((Ok(chunk), i + 1))
    })
}

/// gRPC 形态响应：body + `grpc-status: 0` trailer（trailers 保真断言对象）。
fn grpc_trailer_response() -> axum::response::Response {
    use http_body::Frame;
    use http_body_util::StreamBody;

    // 手工构造带 trailer 的 body：一帧数据 + 一帧 trailers
    let frames = futures::stream::iter(vec![
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(Frame::data(Bytes::from_static(
            b"{\"ok\":true}",
        ))),
        {
            let mut trailers = HeaderMap::new();
            trailers.insert(
                HeaderName::from_static("grpc-status"),
                HeaderValue::from_static("0"),
            );
            Ok(Frame::trailers(trailers))
        },
    ]);
    let body = StreamBody::new(frames);
    axum::http::Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/grpc")
        .body(Body::new(body))
        .unwrap()
}

/// echo：回显上游收到的请求头标记。
fn echo_response(headers: &HeaderMap) -> axum::response::Response {
    let seen = headers
        .get("x-echo")
        .map(|v| v.to_str().unwrap_or_default().to_string())
        .unwrap_or_default();
    let mut resp = axum::http::Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/json");
    if let Some(ct) = headers.get("content-type") {
        resp = resp.header("x-seen-content-type", ct.clone());
    }
    resp.body(Body::from(Bytes::from(format!("{{\"seen\":\"{seen}\"}}"))))
        .unwrap()
}

/// AC-2：h2c prior-knowledge 转发成功（真实 TCP 假上游）。
#[tokio::test]
async fn h2c_prior_knowledge_forward_succeeds() {
    let (address, port, counter) = h2c_fake_upstream().await;
    let rt = runtime_with_instances("demo-provider", &[(address.as_str(), port)], &["h1", "h2"]);
    let app = plugin_router(Arc::clone(&rt));
    let req = common::with_header(get("/proxy/demo-provider/echo"), "x-echo", "h2-first");
    let (status, body) = send_body(&app, req).await;
    assert_eq!(status, 200, "h2 prior-knowledge 转发成功");
    assert!(body.contains("h2-first"), "响应体完整：{body}");
    assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// AC-2（判据量化）：SSE 不断流——首事件 < 400ms（排除全量缓冲）+ 事件计数完整=10。
#[tokio::test]
async fn sse_stream_not_buffered_first_event_early() {
    let (address, port, _) = h2c_fake_upstream().await;
    let rt = runtime_with_instances("demo-provider", &[(address.as_str(), port)], &["h1", "h2"]);
    let app = plugin_router(Arc::clone(&rt));

    // SSE 类请求：Accept: text/event-stream → Streaming 分类 → 无总超时
    let req = common::with_header(
        get("/proxy/demo-provider/sse"),
        "accept",
        "text/event-stream",
    );
    let started = Instant::now();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "text/event-stream"
    );

    // 逐帧读取：首帧到达时刻 < 400ms（上游 100ms 首事件 + 余量；旧 bytes() 实现需
    // 等 ~1s 全量完成才回吐首字节——该断言即改造有效性证明）
    let mut body = resp.into_body();
    let first_frame_started = started;
    let frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .expect("不应挂死")
        .expect("首帧必在")
        .expect("body frame 不出错");
    let first_event_latency = first_frame_started.elapsed();
    let data = frame.into_data().unwrap();
    assert!(
        first_event_latency < Duration::from_millis(400),
        "首事件到达 {:?} 应 < 400ms（SSE 不断流）",
        first_event_latency
    );
    assert!(data.starts_with(b"event: tick"), "SSE 格式：{data:?}");

    // 完整事件序列 = 10（完整性；按 SSE 事件边界计数——h2 按网络分片拆帧，
    // data frame 数不等于事件数）
    let mut payload = data.to_vec();
    loop {
        let next = tokio::time::timeout(Duration::from_secs(2), body.frame())
            .await
            .expect("不应挂死");
        match next {
            None => break,
            Some(Ok(frame)) => payload.extend_from_slice(&frame.into_data().unwrap()),
            Some(Err(e)) => panic!("流读取不应出错：{e}"),
        }
    }
    let text = String::from_utf8_lossy(&payload);
    let count = text.matches("event: tick").count();
    assert_eq!(count, SSE_EVENTS, "事件计数完整：{text}");
}

/// AC-2：gRPC trailers 透传（grpc-status trailer 客户端可见——reqwest 栈会丢失，
/// hyper-util 栈保真，KD-5 的核心断言）。
#[tokio::test]
async fn grpc_trailers_passed_through() {
    let (address, port, _) = h2c_fake_upstream().await;
    let rt = runtime_with_instances("demo-provider", &[(address.as_str(), port)], &["h1", "h2"]);
    let app = plugin_router(Arc::clone(&rt));

    let mut req = common::with_header(
        Request::builder()
            .method("POST")
            .uri("/proxy/demo-provider/grpc")
            .body(Body::from("{}"))
            .unwrap(),
        "content-type",
        "application/grpc+proto",
    );
    let _ = &mut req;
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);

    let mut body = resp.into_body();
    // 数据帧
    let data_frame = body
        .frame()
        .await
        .expect("数据帧必在")
        .expect("frame 不出错");
    let data = data_frame.into_data().unwrap();
    assert_eq!(data.as_ref(), b"{\"ok\":true}");
    // trailers 帧：grpc-status=0 可见
    let trailer_frame = body
        .frame()
        .await
        .expect("trailers 帧必在")
        .expect("frame 不出错");
    let trailers = trailer_frame.into_trailers().expect("trailers 帧保真");
    assert_eq!(trailers.get("grpc-status").unwrap(), "0");
    // EOS
    assert!(body.frame().await.is_none(), "trailers 之后 EOS");
}

/// AC-2（不满足前提时）：h2 未启用 → grpc 形态 503 protocol_disabled（形态守卫），
/// 不静默以 h1 转发。
#[tokio::test]
async fn grpc_form_rejected_when_h2_disabled() {
    let (address, port, _) = h2c_fake_upstream().await;
    let rt = runtime_with_instances(
        "demo-provider",
        &[(address.as_str(), port)],
        &["h1"], // 仅 h1
    );
    let app = plugin_router(Arc::clone(&rt));
    let req = common::with_header(
        Request::builder()
            .method("POST")
            .uri("/proxy/demo-provider/grpc")
            .body(Body::from("{}"))
            .unwrap(),
        "content-type",
        "application/grpc+proto",
    );
    let (status, body) = send_body(&app, req).await;
    assert_eq!(status, 503);
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["code"], "protocol_disabled");
}

/// 辅助：管理面观察出站链（h2 启用后链首为 h2）。
#[tokio::test]
async fn h2_enabled_becomes_chain_head() {
    let (address, port, _) = h2c_fake_upstream().await;
    let rt = runtime_with_instances("demo-provider", &[(address.as_str(), port)], &["h1", "h2"]);
    let plan = rt
        .plugins
        .resolve_outbound(velox_mesh::proxy::RequestClass::Streaming)
        .unwrap();
    assert_eq!(
        plan.chain(),
        &[
            velox_mesh::plugins::Transport::H2,
            velox_mesh::plugins::Transport::H1
        ]
    );
}
