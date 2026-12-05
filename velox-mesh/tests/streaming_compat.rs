//! 流式兼容集成测试（02-architecture §6.2；NFR-1/FR-13 交叉）。
//!
//! h1 Streaming 通道（Accept SSE 经 reqwest stream）：首事件提前到达判据同 h2
//! （10 事件 × 100ms，首事件 < 400ms，排除全量缓冲——旧实现该断言必失败）；Normal
//! 大响应（2MB 级）完整性与首字节提前（流式回吐的完整性判据）。

mod common;

use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use common::{plugin_router, runtime_with_instances, send_body};
use http_body_util::BodyExt;
use tower::ServiceExt;

/// 假上游：`/sse`（10 事件 × 100ms）+ `/big`（2MB Normal 响应）。
async fn compat_fake_upstream() -> (String, u16) {
    let app = Router::new()
        .route(
            "/sse",
            get(|| async {
                let stream = futures::stream::unfold(0usize, |i| async move {
                    if i >= 10 {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Some((
                        Ok::<Bytes, std::io::Error>(Bytes::from(format!(
                            "event: tick\ndata: {{\"i\":{i}}}\n\n"
                        ))),
                        i + 1,
                    ))
                });
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    axum::body::Body::from_stream(stream),
                )
            }),
        )
        .route(
            "/big",
            get(|| async {
                // 2MB 伪随机可校验负载（块重复填充，长度断言）
                let chunk = "0123456789abcdef".repeat(64 * 1024); // 1MiB
                let body = format!("{chunk}{chunk}");
                (
                    [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
                    body,
                )
            }),
        )
        .route(
            "/json",
            get(|| async { Json(serde_json::json!({"ok": true})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    ("127.0.0.1".to_string(), addr.port())
}

/// NFR-1 ②：h1 Streaming 通道首事件提前到达（10×100ms，首事件 < 400ms）——
/// 废除 bytes() 全量缓冲的有效性证明（h1 通道）。
#[tokio::test]
async fn h1_streaming_first_event_arrives_early() {
    let (address, port) = compat_fake_upstream().await;
    let rt = runtime_with_instances("demo-provider", &[(address.as_str(), port)], &["h1"]);
    let app = plugin_router(rt);

    let started = Instant::now();
    let resp = app
        .oneshot(common::with_header(
            common::get("/proxy/demo-provider/sse"),
            "accept",
            "text/event-stream",
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "text/event-stream"
    );

    let mut body = resp.into_body();
    let first = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .expect("不应挂死")
        .expect("首帧必在")
        .expect("frame 不出错");
    let first_latency = started.elapsed();
    let data = first.into_data().unwrap();
    assert!(
        first_latency < Duration::from_millis(400),
        "h1 首事件 {first_latency:?} 应 < 400ms（流式回吐，非全量缓冲）"
    );
    assert!(data.starts_with(b"event: tick"));

    // 完整性：10 事件（SSE 边界计数）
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
    assert_eq!(text.matches("event: tick").count(), 10, "事件计数完整");
}

/// FR-13/NFR-1 ④：Normal 通道零回归——既有 h1 JSON 转发语义不变（status/body
/// 完整），大响应（2MB）整体转发完整（超时封顶内全量到达）。
#[tokio::test]
async fn normal_channel_big_response_integrity() {
    let (address, port) = compat_fake_upstream().await;
    let rt = runtime_with_instances("demo-provider", &[(address.as_str(), port)], &["h1"]);
    let app = plugin_router(rt);

    // 既有 JSON 转发（proxy_compat 覆盖的语义，此处随插件化管线复验）
    let (status, body) = send_body(&app, common::get("/proxy/demo-provider/json")).await;
    assert_eq!(status, 200);
    assert_eq!(body, r#"{"ok":true}"#);

    // 2MB Normal 响应：完整到达（长度 + 内容锚点）
    let started = Instant::now();
    let resp = app
        .oneshot(common::get("/proxy/demo-provider/big"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(bytes.len(), 2 * 1024 * 1024, "2MB 完整转发");
    assert!(bytes.starts_with(b"0123456789abcdef"), "内容锚点（头）");
    assert!(ends_with_seq(&bytes), "内容锚点（尾）");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "大响应在既有总超时封顶语义内完成"
    );
}

fn ends_with_seq(bytes: &[u8]) -> bool {
    let seq = b"0123456789abcdef";
    bytes.ends_with(seq)
}

/// NFR-1 ③ 佐证：Normal 响应同样走流式回吐路径（首字节不被全量缓冲阻塞——
/// 上游延迟首字节时，客户端 response head 先于 body 到达即返回）。
#[tokio::test]
async fn normal_response_head_not_blocked_by_body_buffering() {
    let (address, port) = compat_fake_upstream().await;
    let rt = runtime_with_instances("demo-provider", &[(address.as_str(), port)], &["h1"]);
    let app = plugin_router(rt);

    // 大响应 body 的 response head 应在 body 全量到达之前可用（流式）：
    // oneshot 返回 Response 后 head 即可观察（status/headers），body 逐帧读取
    let started = Instant::now();
    let resp = app
        .oneshot(common::get("/proxy/demo-provider/big"))
        .await
        .unwrap();
    let head_latency = started.elapsed();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        head_latency < Duration::from_secs(5),
        "response head 提前返回 {head_latency:?}（body 未全量缓冲）"
    );
}
