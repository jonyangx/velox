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

use tracing::instrument::WithSubscriber;
use velox_common::test_support::mocks::{
    MockConfigServer, MockInstance, MockRegistryServer, MockUpstreamServer,
};
use velox_common::test_support::{
    capture_logs_async, init_test_tracing, pick_free_port, ChildGuard, TempDirGuard,
};
use velox_mesh::api;
use velox_mesh::config::{DiscoveryMode, LoadBalancerStrategy, PluginsConfig, ProtectionConfig};
use velox_mesh::discovery::{self, Discovery, WatchOptions};
use velox_mesh::protection::ProtectionManager;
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

// ============================================================================
// 005-mesh-resilience-watch 隔离 E2E 扩展（M7–M9）
// ============================================================================

enum DiscoveryDriver {
    Watch(WatchOptions),
    Poll(Duration),
}

/// 在进程内真端口（`127.0.0.1:0`）装配带 Watch/Poll 发现与保护配置的 `velox-mesh`。
async fn spawn_in_process_mesh_with_resilience(
    registry_endpoint: &str,
    driver: DiscoveryDriver,
    lb_strategy: LoadBalancerStrategy,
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
    match driver {
        DiscoveryDriver::Watch(_) => discovery.set_discovery_mode(DiscoveryMode::Watch),
        DiscoveryDriver::Poll(_) => discovery.set_discovery_mode(DiscoveryMode::Poll),
    }
    let _ = discovery.refresh().await;

    let state = Arc::new(MeshState {
        discovery: Arc::clone(&discovery),
        http: proxy_http,
        started_at: Instant::now(),
    });
    let protection = Arc::new(ProtectionManager::new(
        ProtectionConfig::default(),
        lb_strategy,
    ));
    let rt = MeshRuntime::assemble_with_protection(
        Arc::clone(&state),
        &PluginsConfig::default(),
        protection,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .expect("MeshRuntime::assemble_with_protection 失败");

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    rt.plugins.attach_shutdown(shutdown_rx.clone());

    match driver {
        DiscoveryDriver::Watch(opts) => {
            let watch_http = Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(5))
                .no_proxy()
                .build()
                .unwrap();
            let d = Arc::clone(&discovery);
            let sd = shutdown_rx.clone();
            tokio::spawn(discovery::run_watcher(d, watch_http, opts, sd).with_current_subscriber());
        }
        DiscoveryDriver::Poll(interval) => {
            let d = Arc::clone(&discovery);
            let sd = shutdown_rx.clone();
            tokio::spawn(discovery::run_poller(d, interval, sd).with_current_subscriber());
        }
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

// ============================================================================
// M7：Watch 毫秒推送切流 + healthy=false 过滤 + 超时空转 + 断连降级与重连追平
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m7_watch_push_healthy_filter_idle_and_degrade_recovery() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let up_v1 = MockUpstreamServer::start("V1").await;
    let up_v2 = MockUpstreamServer::start("V2").await;
    let up_a = MockUpstreamServer::start("A").await;
    let up_b = MockUpstreamServer::start("B").await;

    mock_reg.control().set_service_instances(
        "watch-svc",
        vec![MockInstance::healthy(
            "watch-svc",
            up_v1.address(),
            up_v1.port(),
        )],
    );

    let ((), logs) = capture_logs_async(async {
        let opts = WatchOptions {
            timeout: Duration::from_secs(1),
            backoff_base: Duration::from_millis(50),
            backoff_max: Duration::from_millis(200),
        };
        let mesh = spawn_in_process_mesh_with_resilience(
            mock_reg.base_url(),
            DiscoveryDriver::Watch(opts),
            LoadBalancerStrategy::RoundRobin,
        )
        .await;
        let client = http_client();

        // 等待首次 Watch 建连并同步初始快照
        let connect_deadline = Instant::now() + Duration::from_secs(2);
        let mut idx1 = None;
        while Instant::now() < connect_deadline {
            let st: Value = client
                .get(format!("{}/api/v1/mesh/status", mesh.admin_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if st["discovery_mode"] == "watch"
                && st["watch_state"] == "connected"
                && st["watch_index"].is_u64()
            {
                idx1 = st["watch_index"].as_u64();
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let idx1 = idx1.expect("Watch 应在 2s 内进入 connected 状态");

        // 初态转发命中 V1
        let r1: Value = client
            .get(format!("{}/proxy/watch-svc/ping", mesh.inbound_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r1["tag"], "V1");

        // TC-6.1 毫秒切流：MockRegistry 切为 V2，500ms 内完成切流且 watch_index 递增
        mock_reg.control().set_service_instances(
            "watch-svc",
            vec![MockInstance::healthy(
                "watch-svc",
                up_v2.address(),
                up_v2.port(),
            )],
        );
        let switch_deadline = Instant::now() + Duration::from_millis(500);
        let mut switched = false;
        while Instant::now() < switch_deadline {
            let r: Value = client
                .get(format!("{}/proxy/watch-svc/ping", mesh.inbound_url))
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
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(switched, "Watch 应在 500ms 内感知变更并切流到 V2");

        let st_after_switch: Value = client
            .get(format!("{}/api/v1/mesh/status", mesh.admin_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_after_switch["discovery_mode"], "watch");
        assert_eq!(st_after_switch["watch_state"], "connected");
        let idx2 = st_after_switch["watch_index"]
            .as_u64()
            .expect("watch_index 应存在");
        assert!(
            idx2 > idx1,
            "切流后 watch_index 应递增：idx1={idx1}, idx2={idx2}"
        );

        // TC-6.2 过滤 healthy=false：同服务推送 A(healthy=true) 与 B(healthy=false)
        let inst_a = MockInstance::healthy("watch-svc", up_a.address(), up_a.port());
        let mut inst_b = MockInstance::healthy("watch-svc", up_b.address(), up_b.port());
        inst_b.healthy = false;
        mock_reg
            .control()
            .set_service_instances("watch-svc", vec![inst_a.clone(), inst_b]);

        let filter_deadline = Instant::now() + Duration::from_secs(1);
        let mut idx3 = None;
        while Instant::now() < filter_deadline {
            let st: Value = client
                .get(format!("{}/api/v1/mesh/status", mesh.admin_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if let Some(cur) = st["watch_index"].as_u64() {
                if cur > idx2 {
                    idx3 = Some(cur);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let idx3 = idx3.expect("Watch 应在 1s 内同步含不健康实例的快照");

        for i in 0..6 {
            let r: Value = client
                .get(format!("{}/proxy/watch-svc/filter?n={i}", mesh.inbound_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(r["tag"], "A", "healthy=false 实例不得被转发命中");
        }
        assert_eq!(
            up_b.control().request_count(),
            0,
            "healthy=false 上游 B 请求计数应恒为 0"
        );

        let routes: Value = client
            .get(format!("{}/api/v1/mesh/routes", mesh.admin_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let watch_routes = routes["services"]["watch-svc"].as_array().unwrap();
        assert_eq!(watch_routes.len(), 1, "/routes 应仅列健康实例 A");
        assert_eq!(watch_routes[0]["instance_id"], inst_a.id);
        assert_eq!(watch_routes[0]["port"], up_a.port());

        // TC-6.3 超时空转：无变更等待 1.5s（至少经历 1 次 timeout_secs=1 空转 200）
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let st_idle: Value = client
            .get(format!("{}/api/v1/mesh/status", mesh.admin_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_idle["discovery_mode"], "watch");
        assert_eq!(
            st_idle["watch_state"], "connected",
            "超时空转后 watch_state 应仍为 connected"
        );
        assert_eq!(st_idle["watch_index"], idx3);
        let idle_resp: Value = client
            .get(format!("{}/proxy/watch-svc/idle", mesh.inbound_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(idle_resp["tag"], "A", "超时空转期间转发应零中断");

        // TC-6.4 断连降级与重连追平：注入 503 → degraded + WARN + 最后快照可用 → 恢复追平 V2
        mock_reg.control().set_unavailable(true);
        let degrade_deadline = Instant::now() + Duration::from_secs(3);
        let mut degraded = false;
        while Instant::now() < degrade_deadline {
            let st: Value = client
                .get(format!("{}/api/v1/mesh/status", mesh.admin_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if st["watch_state"] == "degraded" {
                degraded = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert!(degraded, "MockRegistry 503 后 watch_state 应转为 degraded");

        let degraded_resp: Value = client
            .get(format!("{}/proxy/watch-svc/degraded", mesh.inbound_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            degraded_resp["tag"], "A",
            "Watch 降级期间数据面应继续使用最后快照 A"
        );

        // 恢复并切流 V2 → 自动重连追平
        mock_reg.control().set_service_instances(
            "watch-svc",
            vec![MockInstance::healthy(
                "watch-svc",
                up_v2.address(),
                up_v2.port(),
            )],
        );
        mock_reg.control().set_unavailable(false);

        let recover_deadline = Instant::now() + Duration::from_secs(3);
        let mut recovered = false;
        while Instant::now() < recover_deadline {
            let st: Value = client
                .get(format!("{}/api/v1/mesh/status", mesh.admin_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if st["watch_state"] == "connected"
                && st["watch_index"].as_u64().is_some_and(|i| i > idx3)
            {
                let r: Value = client
                    .get(format!("{}/proxy/watch-svc/recovered", mesh.inbound_url))
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if r["tag"] == "V2" {
                    recovered = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert!(
            recovered,
            "MockRegistry 恢复后 Watch 应自动重连追平 V2 且回到 connected"
        );

        let _ = mesh.shutdown_tx.send(true);
    })
    .await;

    assert!(
        logs.iter()
            .any(|l| l.contains("WARN") && l.contains("registry watch")),
        "Watch 降级时内存日志应捕获 WARN：{logs:?}"
    );
}

// ============================================================================
// M8：discovery_mode=poll 逃生门与 metadata.weight 平滑加权轮询端到端
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m8_discovery_poll_escape_hatch_and_weighted_metadata() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let up_heavy = MockUpstreamServer::start("W3").await;
    let up_light = MockUpstreamServer::start("W1").await;
    let up_next = MockUpstreamServer::start("POLL-V2").await;

    let mut inst_heavy = MockInstance::healthy("wrr-svc", up_heavy.address(), up_heavy.port());
    inst_heavy
        .metadata
        .insert("weight".to_string(), "3".to_string());
    let mut inst_light = MockInstance::healthy("wrr-svc", up_light.address(), up_light.port());
    inst_light
        .metadata
        .insert("weight".to_string(), "1".to_string());
    mock_reg
        .control()
        .set_service_instances("wrr-svc", vec![inst_heavy, inst_light]);

    let mesh = spawn_in_process_mesh_with_resilience(
        mock_reg.base_url(),
        DiscoveryDriver::Poll(Duration::from_millis(100)),
        LoadBalancerStrategy::WeightedRoundRobin,
    )
    .await;
    let client = http_client();

    // 断言管理面状态为 poll 逃生门模式
    let status: Value = client
        .get(format!("{}/api/v1/mesh/status", mesh.admin_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["discovery_mode"], "poll");
    assert_eq!(status["watch_state"], "polling");

    // 8 次转发按权重 3:1（6:2）平滑分发
    let mut tags = Vec::with_capacity(8);
    for i in 0..8 {
        let resp: Value = client
            .get(format!("{}/proxy/wrr-svc/req?i={i}", mesh.inbound_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        tags.push(resp["tag"].as_str().unwrap().to_string());
    }
    let heavy_hits = tags.iter().filter(|t| t.as_str() == "W3").count();
    let light_hits = tags.iter().filter(|t| t.as_str() == "W1").count();
    assert_eq!(
        (heavy_hits, light_hits),
        (6, 2),
        "8 次转发应按 6:2 权重分发，实际序列：{tags:?}"
    );
    assert!(
        !tags.windows(6).any(|w| w.iter().all(|t| t == "W3")),
        "Smooth WRR 不应连续 6 次全打在同一实例：{tags:?}"
    );

    // 验证 Poll 逃生门按周期路径动态刷新
    mock_reg.control().set_service_instances(
        "wrr-svc",
        vec![MockInstance::healthy(
            "wrr-svc",
            up_next.address(),
            up_next.port(),
        )],
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut refreshed = false;
    while Instant::now() < deadline {
        let resp: Value = client
            .get(format!("{}/proxy/wrr-svc/after-poll", mesh.inbound_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if resp["tag"] == "POLL-V2" {
            refreshed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(refreshed, "Poll 模式应按周期刷新切流至 POLL-V2");

    let status_after: Value = client
        .get(format!("{}/api/v1/mesh/status", mesh.admin_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_after["discovery_mode"], "poll");
    assert_eq!(status_after["watch_state"], "polling");
}

// ============================================================================
// M9：005 配置 fail-fast 与挂起 Watch 长轮询下的 SIGINT 优雅关停（真实子进程）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m9_subprocess_resilience_fail_fast_and_watch_graceful_shutdown() {
    let bin = env!("CARGO_BIN_EXE_velox-mesh");
    let dir = TempDirGuard::new("velox-mesh-e2e-m9").unwrap();

    // ① fail-fast 用例 1：watch_timeout_secs=301 越界
    let out_watch_timeout = Command::new(bin)
        .env("VELOX_MESH__REGISTRY__WATCH_TIMEOUT_SECS", "301")
        .env_remove("VELOX_MESH__LOG__LEVEL")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-mesh 失败");
    assert!(
        !out_watch_timeout.status.success(),
        "watch_timeout_secs=301 应启动 fail-fast"
    );
    let stderr_watch = String::from_utf8_lossy(&out_watch_timeout.stderr);
    assert!(
        stderr_watch.contains("watch_timeout_secs"),
        "stderr 应包含 watch_timeout_secs：{stderr_watch}"
    );

    // ② fail-fast 用例 2：failure_rate_threshold=1.5 越界
    let out_cb_threshold = Command::new(bin)
        .env(
            "VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__FAILURE_RATE_THRESHOLD",
            "1.5",
        )
        .env_remove("VELOX_MESH__LOG__LEVEL")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-mesh 失败");
    assert!(
        !out_cb_threshold.status.success(),
        "failure_rate_threshold=1.5 应启动 fail-fast"
    );
    let stderr_cb = String::from_utf8_lossy(&out_cb_threshold.stderr);
    assert!(
        stderr_cb.contains("failure_rate_threshold"),
        "stderr 应包含 failure_rate_threshold：{stderr_cb}"
    );

    // ③ fail-fast 用例 3：rate_limit.enabled=true 但未设 qps 与 max_concurrent
    let out_rl = Command::new(bin)
        .env(
            "VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__ENABLED",
            "true",
        )
        .env_remove("VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__QPS")
        .env_remove("VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__MAX_CONCURRENT")
        .env_remove("VELOX_MESH__LOG__LEVEL")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-mesh 失败");
    assert!(
        !out_rl.status.success(),
        "rate_limit.enabled=true 且 qps/max_concurrent 均为 0 应启动 fail-fast"
    );

    // ④ 挂起 Watch 优雅关停：默认 watch 模式 + watch_timeout_secs=30，SIGINT 后 3s 内退出码 0
    let mock_reg = MockRegistryServer::start().await;
    let mock_up = MockUpstreamServer::start("watch-subproc-upstream").await;
    mock_reg.control().set_service_instances(
        "watch-subproc-svc",
        vec![MockInstance::healthy(
            "watch-subproc-svc",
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
            .env("VELOX_MESH__REGISTRY__WATCH_TIMEOUT_SECS", "30")
            .env_remove("VELOX_MESH__REGISTRY__DISCOVERY_MODE")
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

    let ready_deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < ready_deadline {
        if let Ok(Some(st)) = child.try_wait() {
            panic!("velox-mesh 子进程提前退出：{st}");
        }
        if let Ok(resp) = client
            .get(format!("{admin_base}/api/v1/mesh/status"))
            .send()
            .await
        {
            if resp.status() == StatusCode::OK {
                if let Ok(v) = resp.json::<Value>().await {
                    if v["discovery_mode"] == "watch" && v["watch_state"] == "connected" {
                        ready = true;
                        break;
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        ready,
        "velox-mesh 子进程应在超时前以 discovery_mode=watch、watch_state=connected 就绪"
    );

    // 转发命中 MockUpstreamServer
    let proxied: Value = client
        .get(format!("{inbound_base}/proxy/watch-subproc-svc/hello"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(proxied["tag"], "watch-subproc-upstream");

    // 确认子进程已进入带 index 的 30s 长轮询挂起态
    let park_deadline = Instant::now() + Duration::from_secs(2);
    let mut parked = false;
    while Instant::now() < park_deadline {
        if mock_reg.control().recorded_requests().iter().any(|r| {
            r.path == "/api/v1/registry/watch"
                && r.query
                    .as_deref()
                    .is_some_and(|q| q.contains("index=") && q.contains("timeout_secs=30"))
        }) {
            parked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(parked, "velox-mesh 应已进入 30s watch 长轮询挂起态");

    // 释放空闲连接池后发送 SIGINT：必须在 3s 内（绝不等待 30s watch 超时）以 0 码优雅退出
    drop(client);
    let shutdown_start = Instant::now();
    let exited = child
        .sigint_and_wait(Duration::from_secs(3))
        .await
        .expect("挂起 30s watch 的 velox-mesh 收到 SIGINT 后未在 3s 内优雅退出");
    assert!(
        exited.success(),
        "velox-mesh 收到 SIGINT 应以 0 码优雅退出：{exited:?}"
    );
    assert!(
        shutdown_start.elapsed() < Duration::from_secs(3),
        "优雅退出耗时不应接近 30s watch 超时：{:?}",
        shutdown_start.elapsed()
    );
}
