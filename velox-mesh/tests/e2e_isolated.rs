//! velox-mesh 子系统级隔离 E2E 测试套件（BRD-006：M1–M6）。
//!
//! 隔离边界（所有外部上下游与进程内副作用依赖均 Mock，不启动任何其他真实子系统）：
//! - `velox-registry` → [`MockRegistryServer`]（本地真端口 `127.0.0.1:0`，动态增删实例与 503 故障注入）；
//! - 业务上游服务 → [`MockUpstreamServer`]（HTTP/1.1）+ 本地 h2c/A2A/MCP SSE 假上游（请求计数与内容断言）；
//! - `velox-common` → `velox_common::test_support` 内存日志假 sink 接缝（零磁盘日志文件，断言 `[vx-probe]` / WARN 日志）；
//! - `velox-config` → 现状核实 mesh 尚未直连 config（ADR-0006 后置演进），本套件不夹带业务改造，
//!   同时预置并校验 [`MockConfigServer`] 契约桩以备未来配置中心下发直接挂载；
//! - 主力测试采用进程内真端口 `127.0.0.1:0`（M1–M5），生命周期补充真实 binary 子进程黑盒测试（M6）。

use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use reqwest::Client;
use serde_json::{json, Value};
use tokio::sync::watch;

use velox_common::test_support::mocks::{
    MockConfigServer, MockInstance, MockRegistryServer, MockUpstreamServer,
};
use velox_common::test_support::{
    capture_logs_async, init_test_tracing, pick_free_port, ChildGuard, TempDirGuard,
};
use velox_mesh::api;
use velox_mesh::config::PluginsConfig;
use velox_mesh::discovery::{self, Discovery};
use velox_mesh::proxy::PROBE_LOG_KEYWORD;
use velox_mesh::{serve, MeshRuntime, MeshState};

struct InProcessMesh {
    inbound_url: String,
    admin_url: String,
    rt: Arc<MeshRuntime>,
    shutdown_tx: watch::Sender<bool>,
}

impl Drop for InProcessMesh {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

/// 在进程内真端口（`127.0.0.1:0`）装配完整 `velox-mesh`（含 `serve_inbound`、`admin_router` 与可选 poller）。
async fn spawn_in_process_mesh(
    registry_endpoint: &str,
    plugins_cfg: PluginsConfig,
    poll_interval: Option<Duration>,
) -> InProcessMesh {
    let control_http = Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .build()
        .unwrap();
    let proxy_http = Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
        .unwrap();

    let discovery = Arc::new(Discovery::new(registry_endpoint.to_string(), control_http));
    let _ = discovery.refresh().await;

    let state = Arc::new(MeshState {
        discovery: Arc::clone(&discovery),
        http: proxy_http,
        started_at: Instant::now(),
    });
    let rt = MeshRuntime::assemble(
        Arc::clone(&state),
        &plugins_cfg,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .expect("MeshRuntime::assemble 失败");

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    rt.plugins.attach_shutdown(shutdown_rx.clone());

    if let Some(interval) = poll_interval {
        let d = Arc::clone(&discovery);
        let sd = shutdown_rx.clone();
        tokio::spawn(discovery::run_poller(d, interval, sd));
    }

    let inbound_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let inbound_addr = inbound_listener.local_addr().unwrap();
    let admin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let admin_addr = admin_listener.local_addr().unwrap();

    {
        let rt_in = Arc::clone(&rt);
        let sd_in = shutdown_rx.clone();
        tokio::spawn(async move {
            serve::serve_inbound(inbound_listener, rt_in, sd_in).await;
        });
    }
    {
        let admin_app = api::admin_router(Arc::clone(&rt));
        let mut sd_ad = shutdown_rx.clone();
        tokio::spawn(async move {
            let _ = axum::serve(admin_listener, admin_app)
                .with_graceful_shutdown(async move {
                    let _ = sd_ad.changed().await;
                })
                .await;
        });
    }

    InProcessMesh {
        inbound_url: format!("http://{inbound_addr}"),
        admin_url: format!("http://{admin_addr}"),
        rt,
        shutdown_tx,
    }
}

fn http_client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
        .expect("构建 reqwest 客户端失败")
}

// ============================================================================
// M1：健康检查与管理面全接口（routes / status / plugins / enable / disable）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m1_health_and_admin_endpoints_with_mock_registry() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let upstream = MockUpstreamServer::start("svc-a-1").await;
    mock_reg.control().set_service_instances(
        "svc-a",
        vec![MockInstance::healthy(
            "svc-a",
            upstream.address(),
            upstream.port(),
        )],
    );

    let mesh = spawn_in_process_mesh(mock_reg.base_url(), PluginsConfig::default(), None).await;
    let client = http_client();

    // 数据面与管理面 /healthz
    for url in [
        format!("{}/healthz", mesh.inbound_url),
        format!("{}/healthz", mesh.admin_url),
    ] {
        let v: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
        assert_eq!(v, json!({ "status": "ok", "service": "velox-mesh" }));
    }

    // 管理面 GET /api/v1/mesh/routes
    let routes: Value = client
        .get(format!("{}/api/v1/mesh/routes", mesh.admin_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(routes["services"]["svc-a"].as_array().unwrap().len(), 1);
    assert!(routes["snapshot_age_secs"].is_u64());

    // 管理面 GET /api/v1/mesh/status
    let status: Value = client
        .get(format!("{}/api/v1/mesh/status", mesh.admin_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["registry_endpoint"], mock_reg.base_url());
    assert_eq!(status["service_count"], 1);
    assert_eq!(status["instance_count"], 1);

    // 管理面 GET /api/v1/mesh/plugins（默认 5 插件，h1 enabled）
    let plugins_body: Value = client
        .get(format!("{}/api/v1/mesh/plugins", mesh.admin_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let plugins = plugins_body["plugins"].as_array().unwrap();
    assert_eq!(plugins.len(), 5);
    assert_eq!(
        plugins.iter().find(|p| p["name"] == "h1").unwrap()["state"],
        "enabled"
    );

    // POST enable / disable + 未知插件 404 plugin_not_found
    let enable_h2 = client
        .post(format!("{}/api/v1/mesh/plugins/h2/enable", mesh.admin_url))
        .send()
        .await
        .unwrap();
    assert_eq!(enable_h2.status(), StatusCode::OK);
    assert_eq!(enable_h2.json::<Value>().await.unwrap()["state"], "enabled");

    let disable_h2 = client
        .post(format!("{}/api/v1/mesh/plugins/h2/disable", mesh.admin_url))
        .send()
        .await
        .unwrap();
    assert_eq!(disable_h2.status(), StatusCode::OK);

    let missing_plugin = client
        .post(format!(
            "{}/api/v1/mesh/plugins/nonexistent/enable",
            mesh.admin_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_plugin.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        missing_plugin.json::<Value>().await.unwrap()["code"],
        "plugin_not_found"
    );
}

// ============================================================================
// M2：基础转发、轮询负载均衡、路径/query/头透传与错误契约
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m2_proxy_forwarding_round_robin_passthrough_and_errors() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let up_a = MockUpstreamServer::start("A").await;
    let up_b = MockUpstreamServer::start("B").await;
    let up_err = MockUpstreamServer::start("ERR").await;
    up_err.control().set_fail_500(true);

    let dead_port = pick_free_port();
    mock_reg.control().set_services(BTreeMap::from([
        (
            "demo".to_string(),
            vec![
                MockInstance::healthy("demo", up_a.address(), up_a.port()),
                MockInstance::healthy("demo", up_b.address(), up_b.port()),
            ],
        ),
        (
            "broken".to_string(),
            vec![MockInstance::healthy(
                "broken",
                up_err.address(),
                up_err.port(),
            )],
        ),
        (
            "dead".to_string(),
            vec![MockInstance::healthy("dead", "127.0.0.1", dead_port)],
        ),
    ]));

    let mesh = spawn_in_process_mesh(mock_reg.base_url(), PluginsConfig::default(), None).await;
    let client = http_client();

    // 轮询分发 4 次 + query / 自定义头 / POST body 透传
    let mut tags = Vec::new();
    for i in 0..4 {
        let resp: Value = client
            .post(format!("{}/proxy/demo/api/echo?seq={i}", mesh.inbound_url))
            .header("x-custom-trace", format!("req-{i}"))
            .body(format!("hello-{i}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["method"], "POST");
        assert_eq!(resp["path"], "/api/echo");
        assert_eq!(resp["query"], format!("seq={i}"));
        assert_eq!(resp["body"], format!("hello-{i}"));
        tags.push(resp["tag"].as_str().unwrap().to_string());
    }
    assert_eq!(tags, vec!["A", "B", "A", "B"], "轮询顺序应交替命中 A/B");
    assert_eq!(
        up_a.control().recorded_requests()[0]
            .headers
            .get("x-custom-trace")
            .map(String::as_str),
        Some("req-0")
    );

    // 未知服务 → 404 no_healthy_instance（mesh 稳定错误契约，proxy.rs ProxyError::NoInstance）
    let unknown = client
        .get(format!("{}/proxy/no-such-svc/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        unknown.json::<Value>().await.unwrap()["code"],
        "no_healthy_instance"
    );

    // 上游 500 透传
    let err500 = client
        .get(format!("{}/proxy/broken/fail", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(err500.status(), StatusCode::INTERNAL_SERVER_ERROR);

    // 上游连接拒绝 → 502 upstream_error
    let dead_resp = client
        .get(format!("{}/proxy/dead/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(dead_resp.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(
        dead_resp.json::<Value>().await.unwrap()["code"],
        "upstream_error"
    );
}

// ============================================================================
// M3：多协议插件矩阵（A2A 1.0 / MCP 2026-07-28 SSE / h3→h1 回退 / 运行时启停）
// ============================================================================

async fn spawn_a2a_mcp_mock_upstream() -> (String, u16) {
    let app = Router::new()
        .route(
            "/.well-known/agent-card.json",
            get(|| async { Json(json!({ "protocolVersion": "1.0", "name": "mock-a2a" })) }),
        )
        .route(
            "/a2a/rpc",
            post(|headers: axum::http::HeaderMap, body: Bytes| async move {
                let ct = headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                (
                    [(axum::http::header::CONTENT_TYPE, ct)],
                    Json(json!({ "jsonrpc": "2.0", "echo": String::from_utf8_lossy(&body) })),
                )
            }),
        )
        .route(
            "/mcp",
            post(|| async {
                let stream = futures::stream::iter(vec![
                    Ok::<Bytes, std::io::Error>(Bytes::from(
                        "event: message\ndata: {\"step\":1}\n\n",
                    )),
                    Ok::<Bytes, std::io::Error>(Bytes::from(
                        "event: message\ndata: {\"step\":2}\n\n",
                    )),
                ]);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m3_multi_protocol_a2a_mcp_h3_fallback_and_runtime_toggle() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let (proto_addr, proto_port) = spawn_a2a_mcp_mock_upstream().await;
    let h1_up = MockUpstreamServer::start("h1-fallback").await;

    mock_reg.control().set_services(BTreeMap::from([
        (
            "agent-svc".to_string(),
            vec![MockInstance::healthy("agent-svc", &proto_addr, proto_port)],
        ),
        (
            "h1-only".to_string(),
            vec![MockInstance::healthy(
                "h1-only",
                h1_up.address(),
                h1_up.port(),
            )],
        ),
    ]));

    // 启用 h1 + a2a + mcp + h3（故意不启用 h2，验证 A2A 管理面降级标注 + h3 连接失败回退 h1）
    let mut plugins_cfg = PluginsConfig {
        enabled: vec![
            "h1".to_string(),
            "h3".to_string(),
            "a2a".to_string(),
            "mcp".to_string(),
        ],
        drain_timeout_secs: 1,
        ..PluginsConfig::default()
    };
    plugins_cfg.h3.handshake_timeout_secs = 1;

    let mesh = spawn_in_process_mesh(mock_reg.base_url(), plugins_cfg, None).await;
    let client = http_client();

    // ① A2A 软依赖 h2 未启用 → 管理面 plugins 清单应如实标注降级
    let plugins: Value = client
        .get(format!("{}/api/v1/mesh/plugins", mesh.admin_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let a2a_entry = plugins["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "a2a")
        .unwrap();
    assert_eq!(a2a_entry["state"], "enabled");
    assert!(
        !a2a_entry["degradations"].as_array().unwrap().is_empty(),
        "未启用 h2 时 A2A 应标注软依赖降级：{a2a_entry}"
    );

    // ② A2A 1.0 Agent Card + application/a2a+json MIME 透传
    let card: Value = client
        .get(format!(
            "{}/proxy/agent-svc/.well-known/agent-card.json",
            mesh.inbound_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(card["protocolVersion"], "1.0");

    let rpc = client
        .post(format!("{}/proxy/agent-svc/a2a/rpc", mesh.inbound_url))
        .header("content-type", "application/a2a+json")
        .body(r#"{"method":"tasks/send"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(rpc.status(), StatusCode::OK);
    assert_eq!(
        rpc.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/a2a+json")
    );

    // ③ MCP 2026-07-28 无状态请求 + SSE 流式透传
    let mcp = client
        .post(format!("{}/proxy/agent-svc/mcp", mesh.inbound_url))
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2026-07-28")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","_meta":{}}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(mcp.status(), StatusCode::OK);
    let sse_text = mcp.text().await.unwrap();
    assert!(sse_text.contains("\"step\":1") && sse_text.contains("\"step\":2"));

    // ④ h3 面向 h1-only TCP 上游：连接建立期失败自动回退到 h1 成功
    let fallback: Value = client
        .get(format!("{}/proxy/h1-only/hello", mesh.inbound_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fallback["tag"], "h1-fallback");

    // ⑤ 运行时停用 a2a 插件：a2a 路径返回 503 protocol_disabled，既有 h1 代理零影响
    let dis = client
        .post(format!(
            "{}/api/v1/mesh/plugins/a2a/disable",
            mesh.admin_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(dis.status(), StatusCode::OK);
    let a2a_disabled = client
        .get(format!(
            "{}/proxy/agent-svc/.well-known/agent-card.json",
            mesh.inbound_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(a2a_disabled.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        a2a_disabled.json::<Value>().await.unwrap()["code"],
        "protocol_disabled"
    );

    let h1_still_ok: Value = client
        .get(format!("{}/proxy/h1-only/still-ok", mesh.inbound_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(h1_still_ok["tag"], "h1-fallback");
}

// ============================================================================
// M4：调用链路探测（零上游请求 + LB 游标零扰动 + velox-common 内存日志假 sink 断言）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_trace_probe_zero_upstream_and_memory_log_sink_assertion() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let up_a = MockUpstreamServer::start("A").await;
    let up_b = MockUpstreamServer::start("B").await;
    mock_reg.control().set_service_instances(
        "probe-svc",
        vec![
            MockInstance::healthy("probe-svc", up_a.address(), up_a.port()),
            MockInstance::healthy("probe-svc", up_b.address(), up_b.port()),
        ],
    );

    let mesh = spawn_in_process_mesh(mock_reg.base_url(), PluginsConfig::default(), None).await;
    let client = http_client();

    // 1. 通过真端口发起探测，校验四步 JSON 报告与假上游请求计数 == 0
    let probe_resp: Value = client
        .get(format!("{}/proxy/probe-svc/v1/check?k=1", mesh.inbound_url))
        .header("x-velox-trace-probe", "1")
        .header("authorization", "Bearer super-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe_resp["result"], "ok");
    assert_eq!(probe_resp["steps"].as_array().unwrap().len(), 4);
    assert_eq!(probe_resp["steps"][2]["preview"], true);
    assert!(
        !serde_json::to_string(&probe_resp)
            .unwrap()
            .contains("super-secret"),
        "敏感头值不得泄漏进探测报告"
    );
    assert_eq!(up_a.control().request_count(), 0, "探测不得触发上游调用");
    assert_eq!(up_b.control().request_count(), 0, "探测不得触发上游调用");

    // 2. 经 velox-common 内存日志假 sink 直接断言 [vx-probe] 染色日志（零磁盘文件）
    let router = api::plugin_inbound_router(Arc::clone(&mesh.rt));
    let (report, logs) = capture_logs_async(async move {
        use tower::ServiceExt;
        let req = axum::http::Request::builder()
            .uri("/proxy/probe-svc/v1/dyed")
            .header("x-velox-trace-probe", "1")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    })
    .await;
    let probe_id = report["probe_id"].as_str().unwrap();
    let dyed: Vec<&String> = logs
        .iter()
        .filter(|l| l.contains(PROBE_LOG_KEYWORD) && l.contains(probe_id))
        .collect();
    assert!(
        dyed.len() >= 4,
        "内存 fake sink 应捕获 ≥4 条 [vx-probe] 染色日志：{logs:?}"
    );
    assert_eq!(up_a.control().request_count(), 0);
    assert_eq!(up_b.control().request_count(), 0);
}

// ============================================================================
// M5：服务发现动态刷新 + Mock Registry 故障只读降级 + 恢复追平 + Mock Config 预留契约桩
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m5_discovery_refresh_degradation_recovery_and_reserved_config_stub() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let up_a = MockUpstreamServer::start("V1").await;
    let up_b = MockUpstreamServer::start("V2").await;

    mock_reg.control().set_service_instances(
        "dyn-svc",
        vec![MockInstance::healthy(
            "dyn-svc",
            up_a.address(),
            up_a.port(),
        )],
    );

    // 启短周期 poller（80ms）对接 MockRegistryServer
    let mesh = spawn_in_process_mesh(
        mock_reg.base_url(),
        PluginsConfig::default(),
        Some(Duration::from_millis(80)),
    )
    .await;
    let client = http_client();

    // ① 初始转发命中 V1
    let r1: Value = client
        .get(format!("{}/proxy/dyn-svc/p", mesh.inbound_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r1["tag"], "V1");

    // ② Mock Registry 动态切换实例为 V2 → 等待 poller 刷新生效
    mock_reg.control().set_service_instances(
        "dyn-svc",
        vec![MockInstance::healthy(
            "dyn-svc",
            up_b.address(),
            up_b.port(),
        )],
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut switched = false;
    while Instant::now() < deadline {
        let r: Value = client
            .get(format!("{}/proxy/dyn-svc/p", mesh.inbound_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if r["tag"] == "V2" {
            switched = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(switched, "poller 应自动刷新并切流到 V2");

    // ③ 注入 Mock Registry 503 不可用 → mesh 必须只读降级继续使用最后快照（V2）
    mock_reg.control().set_unavailable(true);
    let (_, warn_logs) = capture_logs_async(async {
        let err = mesh.rt.mesh.discovery.refresh().await;
        assert!(err.is_err(), "Registry 503 时 refresh 应返回 Err");
    })
    .await;
    let _ = warn_logs;

    let degraded: Value = client
        .get(format!("{}/proxy/dyn-svc/p", mesh.inbound_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        degraded["tag"], "V2",
        "Registry 不可达时应沿用最后快照只读降级"
    );

    // ④ Mock Registry 恢复并切回 V1 → 自动追平
    mock_reg.control().set_service_instances(
        "dyn-svc",
        vec![MockInstance::healthy(
            "dyn-svc",
            up_a.address(),
            up_a.port(),
        )],
    );
    mock_reg.control().set_unavailable(false);
    let deadline2 = Instant::now() + Duration::from_secs(3);
    let mut recovered = false;
    while Instant::now() < deadline2 {
        let r: Value = client
            .get(format!("{}/proxy/dyn-svc/p", mesh.inbound_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if r["tag"] == "V1" {
            recovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(recovered, "Registry 恢复后 mesh 应自动追平快照");

    // ⑤ 预留 Mock Config Server 契约桩（BRD-006 A2/C3）：
    //    velox-mesh 当前尚未直连 velox-config，本需求不夹带业务改造；此处校验公共
    //    MockConfigServer 契约桩就绪，待未来配置中心下发 ADR 落地后直接挂载。
    let mock_cfg = MockConfigServer::start().await;
    mock_cfg
        .control()
        .set_value("velox-mesh", "plugins", json!({ "enabled": ["h1", "h2"] }));
    let stub_val: Value = client
        .get(format!(
            "{}/api/v1/config/velox-mesh/plugins",
            mock_cfg.base_url()
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stub_val, json!({ "enabled": ["h1", "h2"] }));
}

// ============================================================================
// M6：进程生命周期黑盒补充（真实 binary 对接 Mock Registry + fail-fast + SIGINT 优雅退出）
// ============================================================================

#[tokio::test]
async fn m6_subprocess_with_mock_registry_fail_fast_and_graceful_shutdown() {
    let bin = env!("CARGO_BIN_EXE_velox-mesh");
    let dir = TempDirGuard::new("velox-mesh-e2e-m6").unwrap();

    // ① 插件版本声明失配 fail-fast
    let out_mismatch = Command::new(bin)
        .env("VELOX_MESH__PLUGINS__VERSIONS__H2", "RFC 9999")
        .env_remove("VELOX_MESH__LOG__LEVEL")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-mesh 失败");
    assert!(
        !out_mismatch.status.success(),
        "版本声明失配应启动 fail-fast"
    );
    let stderr = String::from_utf8_lossy(&out_mismatch.stderr);
    assert!(stderr.contains("RFC 9999"), "stderr 应含期望值：{stderr}");

    // ② 非法日志级别 fail-fast
    let out_bad_log = Command::new(bin)
        .env("VELOX_MESH__LOG__LEVEL", "invalid_level")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-mesh 失败");
    assert!(
        !out_bad_log.status.success(),
        "非法日志级别应启动 fail-fast"
    );

    // ③ 正常启动真实 binary 对接本地 MockRegistryServer + MockUpstreamServer（零真实控制面）
    let mock_reg = MockRegistryServer::start().await;
    let mock_up = MockUpstreamServer::start("subproc-upstream").await;
    mock_reg.control().set_service_instances(
        "subproc-svc",
        vec![MockInstance::healthy(
            "subproc-svc",
            mock_up.address(),
            mock_up.port(),
        )],
    );

    let inbound_port = pick_free_port();
    let admin_port = pick_free_port();
    let log_dir = dir.path().join("logs");

    let mut child = ChildGuard::new(
        Command::new(bin)
            .env(
                "VELOX_MESH__SERVER__INBOUND_ADDR",
                format!("127.0.0.1:{inbound_port}"),
            )
            .env(
                "VELOX_MESH__SERVER__ADMIN_ADDR",
                format!("127.0.0.1:{admin_port}"),
            )
            .env("VELOX_MESH__REGISTRY__ENDPOINT", mock_reg.base_url())
            .env("VELOX_MESH__REGISTRY__POLL_SECS", "1")
            .env("VELOX_MESH__LOG__DIR", &log_dir)
            .env("VELOX_MESH__LOG__LEVEL", "warn")
            .env_remove("RUST_LOG")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("启动 velox-mesh 失败"),
    );

    let client = http_client();
    let inbound_base = format!("http://127.0.0.1:{inbound_port}");
    let admin_base = format!("http://127.0.0.1:{admin_port}");

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < deadline {
        if let Ok(Some(st)) = child.try_wait() {
            panic!("velox-mesh 子进程提前退出：{st}");
        }
        if let Ok(resp) = client.get(format!("{admin_base}/healthz")).send().await {
            if resp.status() == StatusCode::OK {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "velox-mesh 子进程未在超时前就绪");

    // 经真实 mesh 二进制数据面转发命中 MockUpstreamServer
    let proxied: Value = client
        .get(format!("{inbound_base}/proxy/subproc-svc/hello"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(proxied["tag"], "subproc-upstream");
    assert!(
        mock_reg.control().request_count() >= 1,
        "velox-mesh 应已向 MockRegistryServer 拉取快照"
    );

    // SIGINT 优雅退出
    let exited = child
        .sigint_and_wait(Duration::from_secs(5))
        .await
        .expect("velox-mesh 收到 SIGINT 后未在 5s 内优雅退出");
    assert!(
        exited.success(),
        "velox-mesh 收到 SIGINT 应以 0 码优雅退出：{exited:?}"
    );
}
