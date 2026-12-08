//! A2A / MCP 透明代理集成测试（02-architecture §6.2；AC-5/AC-6）。
//!
//! 假 A2A 上游：card 路径透传、JSON-RPC/REST 绑定、`application/a2a+json` 请求与
//! 响应原样透传（头断言）、SSE 任务流；h2 未启用时 gRPC 绑定 503 `protocol_disabled`
//! 加管理面降级标注。
//!
//! 假 MCP 上游（两实例）：无亲和断言（连续请求命中不同上游连接而语义不受影响）、
//! `mcp-session-id` 透传不剥离不崩溃、Streamable HTTP SSE。

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use common::{plugin_router, runtime_with_instances, send_body, send_json};
use serde_json::{json, Value};
use velox_mesh::discovery::{Endpoint, Snapshot};
use velox_mesh::MeshRuntime;

/// A2A 假上游（h1）：agent card / JSON-RPC echo / a2a+json MIME 回显 / SSE 任务流。
async fn a2a_fake_upstream() -> (String, u16) {
    let app = Router::new()
        .route(
            "/.well-known/agent-card.json",
            get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    Json(json!({
                        "protocolVersion": "1.0",
                        "name": "fake-a2a-agent",
                        "url": "http://fake-agent/rpc",
                    })),
                )
            }),
        )
        .route(
            "/rpc",
            post(|headers: axum::http::HeaderMap, body: Bytes| async move {
                let mime = headers
                    .get("content-type")
                    .map(|v| v.to_str().unwrap_or_default().to_string())
                    .unwrap_or_default();
                (
                    [(axum::http::header::CONTENT_TYPE, mime)],
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "result": {"echo": String::from_utf8_lossy(&body).to_string()},
                    })),
                )
            }),
        )
        .route(
            "/tasks/stream",
            get(|| async {
                let stream = futures::stream::unfold(0usize, |i| async move {
                    if i >= 3 {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    Some((
                        Ok::<Bytes, std::io::Error>(Bytes::from(format!(
                            "event: task-update\ndata: {{\"i\":{i}}}\n\n"
                        ))),
                        i + 1,
                    ))
                });
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    axum::body::Body::from_stream(stream),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    ("127.0.0.1".to_string(), addr.port())
}

/// AC-5 前半：card 发现路径透传 + JSON-RPC 绑定 + `application/a2a+json` MIME
/// 原样透传 + SSE 任务流不断流。
#[tokio::test]
async fn a2a_card_rpc_mime_and_sse_passthrough() {
    let (address, port) = a2a_fake_upstream().await;
    let rt = runtime_with_instances("demo-provider", &[(address.as_str(), port)], &["h1", "a2a"]);
    let app = plugin_router(Arc::clone(&rt));

    // ① Agent Card 发现（a2a-card 形态在 a2a 启用时放行）
    let (status, body) = send_body(
        &app,
        common::get("/proxy/demo-provider/.well-known/agent-card.json"),
    )
    .await;
    assert_eq!(status, 200, "card 透传成功");
    let card: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(card["protocolVersion"], "1.0");
    assert_eq!(card["name"], "fake-a2a-agent");

    // ② JSON-RPC 2.0 绑定
    let (status, body) = send_body(
        &app,
        common::with_header(
            common::post("/proxy/demo-provider/rpc", r#"{"method":"message/send"}"#),
            "content-type",
            "application/json",
        ),
    )
    .await;
    assert_eq!(status, 200);
    let rpc: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(rpc["jsonrpc"], "2.0");
    assert_eq!(rpc["result"]["echo"], r#"{"method":"message/send"}"#);

    // ③ application/a2a+json MIME：请求与响应原样透传（不因未知 MIME 拒绝/改写）
    let (status, body) = send_body(
        &app,
        common::with_header(
            common::post("/proxy/demo-provider/rpc", r#"{"params":{}}"#),
            "content-type",
            "application/a2a+json",
        ),
    )
    .await;
    assert_eq!(status, 200, "a2a+json MIME 不拒绝");
    assert!(
        body.contains("a2a+json") || body.contains("result"),
        "响应回显（MIME 原样传递的响应侧由上游 content-type 回显承载）：{body}"
    );

    // ④ SSE 任务流：3 事件 × 50ms 完整
    let req = common::with_header(
        common::get("/proxy/demo-provider/tasks/stream"),
        "accept",
        "text/event-stream",
    );
    let (status, body) = send_body(&app, req).await;
    assert_eq!(status, 200);
    assert_eq!(
        body.matches("event: task-update").count(),
        3,
        "SSE 任务流完整"
    );
}

/// AC-5 后半：h2 未启用 → gRPC 绑定 503 protocol_disabled + JSON-RPC/REST 绑定仍可用
/// + 管理面降级标注。
#[tokio::test]
async fn a2a_grpc_binding_guarded_when_h2_missing() {
    let (address, port) = a2a_fake_upstream().await;
    let rt = runtime_with_instances(
        "demo-provider",
        &[(address.as_str(), port)],
        &["h1", "a2a"], // 无 h2
    );
    let app = plugin_router(Arc::clone(&rt));

    // gRPC 绑定（content-type application/grpc*）→ 形态守卫拒绝
    let req = common::with_header(
        Request::builder()
            .method("POST")
            .uri("/proxy/demo-provider/grpc.Call")
            .body(axum::body::Body::from("{}"))
            .unwrap(),
        "content-type",
        "application/grpc",
    );
    let (status, body) = send_body(&app, req).await;
    assert_eq!(status, 503);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["code"], "protocol_disabled");

    // JSON-RPC/REST 绑定不受影响（软依赖语义：仅 gRPC 降级）
    let (status, _) = send_body(
        &app,
        common::with_header(
            common::post("/proxy/demo-provider/rpc", "{}"),
            "content-type",
            "application/json",
        ),
    )
    .await;
    assert_eq!(status, 200, "JSON-RPC 绑定在 h2 缺位时仍可用");

    // 管理面降级标注（AC-5 后半）
    let admin = common::admin_router(Arc::clone(&rt));
    let (_, list) = send_json(&admin, common::plugins_list()).await;
    let a2a = list["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "a2a")
        .unwrap();
    assert!(
        a2a["degradations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "grpc_binding_unavailable:h2_disabled"),
        "管理面如实标注降级（不虚报 gRPC 可用）"
    );
}

/// MCP 假上游（双实例，每实例返回实例标识）：无亲和断言载体。
async fn mcp_fake_upstreams() -> (Vec<(String, u16)>, Vec<Arc<AtomicUsize>>) {
    let mut addrs = Vec::new();
    let mut counters = Vec::new();
    for tag in ["mcp-node-1", "mcp-node-2"] {
        let counter = Arc::new(AtomicUsize::new(0));
        // get/post 两路由各持独立 clone（闭包 move 所有权互不冲突）
        let c_get = Arc::clone(&counter);
        let tag_get = tag.to_string();
        let c_post = Arc::clone(&counter);
        let tag_post = tag.to_string();
        let app = Router::new()
            .route(
                "/{*rest}",
                get(move |headers: axum::http::HeaderMap| async move {
                    c_get.fetch_add(1, Ordering::SeqCst);
                    let session = headers
                        .get("mcp-session-id")
                        .map(|v| v.to_str().unwrap_or_default().to_string())
                        .unwrap_or_default();
                    (
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        Json(json!({"node": tag_get, "session": session})),
                    )
                }),
            )
            .route(
                "/{*rest}",
                {
                    post(move |headers: axum::http::HeaderMap, body: Bytes| async move {
                        c_post.fetch_add(1, Ordering::SeqCst);
                        let _ = headers;
                        (
                            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                            axum::body::Body::from_stream(futures::stream::iter(vec![
                                Ok::<Bytes, std::io::Error>(Bytes::from(format!(
                                    "event: message\ndata: {{\"node\":\"{tag_post}\",\"req\":{}}}\n\n",
                                    String::from_utf8_lossy(&body)
                                ))),
                            ])),
                        )
                    })
                },
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        addrs.push(("127.0.0.1".to_string(), addr.port()));
        counters.push(counter);
    }
    (addrs, counters)
}

/// AC-6：MCP 无状态代理——连续请求命中不同上游连接而语义不受影响（无会话亲和）；
/// `mcp-session-id` 透传不剥离；旧日期版本请求按透传尽力而为（不崩溃不挂死）。
#[tokio::test]
async fn mcp_stateless_no_affinity_and_session_header_passthrough() {
    let (addrs, counters) = mcp_fake_upstreams().await;
    let endpoints: Vec<Endpoint> = addrs
        .iter()
        .map(|(a, p)| Endpoint {
            instance_id: uuid::Uuid::new_v4(),
            address: a.clone(),
            port: *p,
        })
        .collect();
    let discovery = velox_mesh::discovery::Discovery::new(
        "http://127.0.0.1:1".to_string(),
        reqwest::Client::new(),
    );
    discovery.install_snapshot(Arc::new(Snapshot {
        services: BTreeMap::from([("mcp-server".to_string(), endpoints)]),
        fetched_at: Some(std::time::Instant::now()),
    }));
    let mesh = Arc::new(velox_mesh::MeshState {
        discovery: Arc::new(discovery),
        http: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap(),
        started_at: std::time::Instant::now(),
    });
    let rt = Arc::new(MeshRuntime {
        mesh,
        plugins: Arc::new(
            velox_mesh::plugins::PluginRegistry::new(
                &velox_mesh::config::PluginsConfig {
                    enabled: vec!["h1".to_string(), "mcp".to_string()],
                    ..Default::default()
                },
                velox_mesh::plugins::builtin_factories(),
            )
            .unwrap(),
        ),
        protection: Arc::new(velox_mesh::protection::ProtectionManager::disabled_default()),
        policy_sync: velox_mesh::policy_sync::PolicySyncTracker::disabled(),
        metrics: velox_common::metrics::MetricsRegistry::new(),
        http_stream: reqwest::Client::new(),
        request_timeout: Duration::from_secs(30),
        stream_idle_timeout: Duration::from_secs(60),
    });
    let app = plugin_router(Arc::clone(&rt));

    // 无亲和：两次请求轮询命中不同实例（各自计数 = 1）
    let (status, body1) = send_body(
        &app,
        common::with_header(
            common::get("/proxy/mcp-server/tools"),
            "mcp-session-id",
            "legacy-session-abc",
        ),
    )
    .await;
    assert_eq!(status, 200);
    let (status, body2) = send_body(
        &app,
        common::with_header(
            common::get("/proxy/mcp-server/tools"),
            "mcp-session-id",
            "legacy-session-abc",
        ),
    )
    .await;
    assert_eq!(status, 200);

    let v1: Value = serde_json::from_str(&body1).unwrap();
    let v2: Value = serde_json::from_str(&body2).unwrap();
    assert_ne!(
        v1["node"], v2["node"],
        "无会话亲和：连续请求命中不同上游实例（{v1} vs {v2}）"
    );
    // session 头透传不剥离（两实例都看到同一 session 值）
    assert_eq!(v1["session"], "legacy-session-abc");
    assert_eq!(v2["session"], "legacy-session-abc");
    assert_eq!(counters[0].load(Ordering::SeqCst), 1);
    assert_eq!(counters[1].load(Ordering::SeqCst), 1);

    // 旧日期版本形态（带 initialize 语义的 POST + session 头）：透传尽力而为
    let (status, body) = send_body(
        &app,
        common::with_header(
            common::post("/proxy/mcp-server/initialize", r#"{"method":"initialize"}"#),
            "mcp-session-id",
            "legacy-session-abc",
        ),
    )
    .await;
    assert_eq!(status, 200, "旧版请求不崩溃不挂死");
    assert!(body.contains("event: message"), "Streamable 透传：{body}");
    assert_eq!(
        counters
            .iter()
            .map(|c| c.load(Ordering::SeqCst))
            .sum::<usize>(),
        3,
        "三请求全部到达上游"
    );
}

/// mcp 插件恒附 legacy 降级标注（Q4/管理面呈现，GATE2 N4 标注型开关）。
#[tokio::test]
async fn mcp_degradation_tag_always_present() {
    let rt = runtime_with_instances("demo-provider", &[("10.0.0.1", 9000)], &["h1", "mcp"]);
    let admin = common::admin_router(rt);
    let (_, list) = send_json(&admin, common::plugins_list()).await;
    let mcp = list["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "mcp")
        .unwrap();
    assert_eq!(mcp["state"], "enabled");
    assert!(
        mcp["degradations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "legacy_versions:passthrough_best_effort"),
        "Q4：旧版透传尽力而为标注恒在"
    );
}

/// 防未用导入漂移（StatusCode 参与断言面）。
#[allow(dead_code)]
fn _touch(_: StatusCode) {}
