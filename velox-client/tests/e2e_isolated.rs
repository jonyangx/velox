//! velox-client（Rust 参考实现）子系统级隔离 E2E 测试套件（BRD-006：K1–K6）。
//!
//! 隔离边界：SDK 全部出站调用仅指向 `velox_common::test_support::mocks` 提供的本地
//! Mock Registry / Mock Config / Mock Mesh（真端口 `127.0.0.1:0`，契约对齐
//! `velox-mono/docs/specs/003-velox-client/semantic-spec.md`）；日志依赖经内存 Stub Logger
//! （SDK `logger` 钩子）断言，无磁盘副作用；不启动任何真实 velox 子系统。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use serde_json::json;
use velox_client::configcenter::poll::ConfigPollCallback;
use velox_client::configcenter::types::NamespaceValues;
use velox_client::error::VeloxError;
use velox_client::headers::{HeaderInjector, InjectContext};
use velox_client::logging::{ClientEvent, ClientLogger};
use velox_client::mesh::MeshRequest;
use velox_client::registry::{ChangeEvent, DeregisterOutcome, RegisterRequest, WatchCallback};
use velox_client::retry::RetryPolicy;
use velox_client::settings::{ClientSettings, SnapshotCacheSetting};
use velox_client::VeloxClient;
use velox_common::test_support::mocks::{
    MockConfigServer, MockInstance, MockMeshServer, MockRegistryServer, MockResponseSpec,
};

/// 内存 Stub Logger：记录 SDK 事件（E1–E8）供断言。
#[derive(Default)]
struct StubLogger(Mutex<Vec<(ClientEvent, String)>>);

impl StubLogger {
    fn has(&self, ev: ClientEvent) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(e, _)| *e == ev)
    }
    fn details(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(e, d)| format!("{} {d}", e.as_str()))
            .collect()
    }
}

impl ClientLogger for StubLogger {
    fn event(&self, event: ClientEvent, detail: &str) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((event, detail.to_string()));
    }
}

fn fast(max_attempts: u32) -> RetryPolicy {
    RetryPolicy {
        max_attempts,
        base_delay_ms: 10,
        max_delay_ms: 40,
        jitter: false,
    }
}

fn base_builder(reg: &str, cfg: &str, mesh: &str) -> velox_client::ClientSettingsBuilder {
    ClientSettings::builder()
        .registry_endpoint(reg)
        .config_endpoint(cfg)
        .mesh_endpoint(mesh)
        .request_timeout_ms(2000)
        .retry_read(fast(5))
}

async fn wait_until<F: Fn() -> bool>(deadline: Duration, f: F) -> bool {
    let end = Instant::now() + deadline;
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

// ============================================================================
// K1：配置与地址解析（构造参数 > 环境变量 > 默认值；非法参数构造期拒绝）
// ============================================================================

#[test]
fn k1_settings_resolution_priority_and_invalid_parameter() {
    // 本测试是该二进制内唯一触碰 VELOX_CLIENT__* 环境变量的用例；其余用例均显式传参（构造参数优先）
    std::env::set_var("VELOX_CLIENT__REGISTRY_ENDPOINT", "http://10.9.9.9:18300");
    std::env::remove_var("VELOX_CLIENT__CONFIG_ENDPOINT");
    std::env::remove_var("VELOX_CLIENT__MESH_ENDPOINT");

    let s = ClientSettings::builder().build().unwrap();
    assert_eq!(s.registry_endpoint, "http://10.9.9.9:18300", "env 覆盖默认");
    assert_eq!(s.config_endpoint, "http://127.0.0.1:8200", "缺省取默认");
    assert_eq!(s.mesh_endpoint, "http://127.0.0.1:8100");
    assert_eq!(s.heartbeat_interval_secs, 10, "默认 ttl/3 = 10");

    let s2 = ClientSettings::builder()
        .registry_endpoint("http://127.0.0.1:1")
        .build()
        .unwrap();
    assert_eq!(
        s2.registry_endpoint, "http://127.0.0.1:1",
        "构造参数优先于 env"
    );
    std::env::remove_var("VELOX_CLIENT__REGISTRY_ENDPOINT");

    for bad in [
        ClientSettings::builder()
            .registry_endpoint("not a url")
            .build(),
        ClientSettings::builder()
            .heartbeat_ttl_secs(3)
            .heartbeat_interval_secs(3)
            .build(),
        ClientSettings::builder().watch_timeout_secs(301).build(),
        ClientSettings::builder().config_poll_interval_ms(0).build(),
        ClientSettings::builder().retry_read(fast(0)).build(),
    ] {
        assert!(
            matches!(bad, Err(VeloxError::InvalidParameter { .. })),
            "非法参数应构造期拒绝：{bad:?}"
        );
    }
}

// ============================================================================
// K2：注册生命周期（register → 自动心跳 → 404 终态停任务 → 显式 deregister 幂等 → close）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn k2_lifecycle_against_mock_registry() {
    let reg = MockRegistryServer::start().await;
    let logger = Arc::new(StubLogger::default());
    let settings = base_builder(reg.base_url(), reg.base_url(), reg.base_url())
        .heartbeat_ttl_secs(3)
        .heartbeat_interval_secs(1)
        .retry_write(fast(1))
        .build()
        .unwrap();
    let client = VeloxClient::new(settings).unwrap();
    client.set_logger(logger.clone());

    // register：Mock Registry 收到 POST，实例可被查询
    let handle = client
        .register(RegisterRequest::new("k2-svc", "127.0.0.1", 9100).with_metadata("zone", "az1"))
        .await
        .unwrap();
    assert!(logger.has(ClientEvent::RegisterOk));
    let listed = client.list_instances("k2-svc", true).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, handle.id());
    assert_eq!(
        listed[0].metadata.get("zone").map(String::as_str),
        Some("az1")
    );

    // 自动心跳：≥1 次 PUT .../heartbeat 到达 Mock Registry
    let ctrl = Arc::clone(reg.control());
    let hb_seen = wait_until(Duration::from_secs(3), || {
        ctrl.recorded_requests()
            .iter()
            .any(|r| r.method == "PUT" && r.path.ends_with("/heartbeat"))
    })
    .await;
    assert!(hb_seen, "SDK 应按间隔自动心跳");

    // 显式 deregister 幂等：首次 Deregistered，再次 AlreadyDeregistered（不发请求）
    assert_eq!(
        client.deregister(&handle).await.unwrap(),
        DeregisterOutcome::Deregistered
    );
    let before = reg.control().request_count();
    assert_eq!(
        client.deregister(&handle).await.unwrap(),
        DeregisterOutcome::AlreadyDeregistered
    );
    assert_eq!(reg.control().request_count(), before, "本地幂等不应发请求");
    assert!(matches!(
        client.list_instances("k2-svc", true).await,
        Err(VeloxError::Api { ref code, status: 404, .. }) if code == "service_not_found"
    ));

    // 404 instance_not_found 终态：心跳任务停止并发 E3 terminal
    let h2 = client
        .register(RegisterRequest::new("k2-svc", "127.0.0.1", 9101))
        .await
        .unwrap();
    reg.control().set_heartbeat_404(true);
    let lg = Arc::clone(&logger);
    let terminal = wait_until(Duration::from_secs(3), || {
        lg.details()
            .iter()
            .any(|d| d.contains("terminal: instance_not_found"))
    })
    .await;
    assert!(
        terminal,
        "心跳 404 应停任务并发 E3 终态：{:?}",
        logger.details()
    );
    reg.control().set_heartbeat_404(false);

    // 写操作快速失败：persist_failed → 立即 Api 500 + E5（max_attempts=1）
    reg.control().set_persist_failed(true);
    let err = client
        .register(RegisterRequest::new("k2-svc", "127.0.0.1", 9102))
        .await
        .unwrap_err();
    assert!(
        matches!(err, VeloxError::Api { ref code, status: 500, .. } if code == "persist_failed")
    );
    assert!(logger.has(ClientEvent::WriteFailFast));
    reg.control().set_persist_failed(false);

    let _ = client.deregister(&h2).await;
    client.close().await;
    assert!(matches!(
        client.list_services().await,
        Err(VeloxError::Closed)
    ));
}

// ============================================================================
// K3：服务发现与降级（直连 / 缓存命中 / Mock Registry 故障只读降级 / NoSnapshot / 恢复刷新）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn k3_discovery_cache_degrade_and_recovery() {
    let reg = MockRegistryServer::start().await;
    reg.control().set_services(BTreeMap::from([(
        "k3-svc".to_string(),
        vec![MockInstance::healthy("k3-svc", "10.0.0.1", 9000)],
    )]));
    let logger = Arc::new(StubLogger::default());
    let settings = base_builder(reg.base_url(), reg.base_url(), reg.base_url())
        .retry_read(fast(1))
        .snapshot_cache(SnapshotCacheSetting::Enabled {
            refresh_interval_secs: None,
            max_staleness_secs: 0,
        })
        .build()
        .unwrap();
    let client = VeloxClient::new(settings).unwrap();
    client.set_logger(logger.clone());

    assert_eq!(client.list_services().await.unwrap(), vec!["k3-svc"]);
    let live = client.list_instances_cached("k3-svc", true).await.unwrap();
    assert!(!live.degraded);
    assert_eq!(live.data.len(), 1);

    // 控制面故障：只读降级命中最后快照（degraded=true + E4），未缓存键 NoSnapshot
    // （max_staleness=0 时同毫秒内读取视为新鲜：先让快照超龄 ≥1ms，确保走 live→降级路径）
    reg.control().set_unavailable(true);
    tokio::time::sleep(Duration::from_millis(5)).await;
    let degraded = client.list_instances_cached("k3-svc", true).await.unwrap();
    assert!(degraded.degraded);
    assert_eq!(degraded.data[0].address, "10.0.0.1");
    assert!(logger.has(ClientEvent::DegradedRead));
    assert!(matches!(
        client.list_instances_cached("never-cached", true).await,
        Err(VeloxError::NoSnapshot { .. })
    ));

    // 恢复后刷新：数据追平新实例
    reg.control().set_unavailable(false);
    reg.control().set_service_instances(
        "k3-svc",
        vec![MockInstance::healthy("k3-svc", "10.0.0.2", 9001)],
    );
    let refreshed = client.refresh_instances("k3-svc", true).await.unwrap();
    assert_eq!(refreshed[0].address, "10.0.0.2");
    let after = client.list_instances_cached("k3-svc", true).await.unwrap();
    assert!(!after.degraded);
    client.close().await;
}

// ============================================================================
// K4：Watch 订阅（首轮快照 / 挂起-变更回调 / 空转不回调 / 503 断线退避重连无缝恢复）
// ============================================================================

struct Recorder(Mutex<Vec<u64>>);

impl WatchCallback for Recorder {
    fn on_change(&self, event: &ChangeEvent) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event.index);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn k4_watch_session_against_mock_registry() {
    let reg = MockRegistryServer::start().await;
    reg.control().set_service_instances(
        "k4-svc",
        vec![MockInstance::healthy("k4-svc", "10.0.0.1", 9000)],
    ); // index=1
    let logger = Arc::new(StubLogger::default());
    let settings = base_builder(reg.base_url(), reg.base_url(), reg.base_url())
        .watch_timeout_secs(1)
        .watch_request_margin_ms(1000)
        .build()
        .unwrap();
    let client = VeloxClient::new(settings).unwrap();
    client.set_logger(logger.clone());
    let session = client.watch();
    let rec = Arc::new(Recorder(Mutex::new(Vec::new())));
    let _guard = session.on_change(rec.clone());

    let r = Arc::clone(&rec);
    assert!(
        wait_until(Duration::from_secs(3), || r.0.lock().unwrap().contains(&1)).await,
        "首轮应立即回调快照 index=1"
    );

    // 空转（超时 200 同 index）不回调：等待 >1 个 watch 超时窗口
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(rec.0.lock().unwrap().len(), 1, "空转不应回调");

    // 挂起期间变更 → 即时唤醒回调 index=2
    reg.control().set_service_instances(
        "k4-svc",
        vec![
            MockInstance::healthy("k4-svc", "10.0.0.1", 9000),
            MockInstance::healthy("k4-svc", "10.0.0.2", 9001),
        ],
    );
    let r = Arc::clone(&rec);
    assert!(wait_until(Duration::from_secs(2), || r.0.lock().unwrap().contains(&2)).await);

    // 控制面 503：E8 重连事件；恢复后从最后 index 无缝续订并回调新变更
    reg.control().set_unavailable(true);
    let lg = Arc::clone(&logger);
    assert!(
        wait_until(Duration::from_secs(3), || lg
            .has(ClientEvent::WatchReconnect))
        .await,
        "断线应发 E8"
    );
    reg.control().set_service_instances("k4-svc", vec![]); // index=3（故障期间发生的变更）
    reg.control().set_unavailable(false);
    let r = Arc::clone(&rec);
    assert!(
        wait_until(Duration::from_secs(3), || r.0.lock().unwrap().contains(&3)).await,
        "恢复后应以响应 index 纠正并回调故障期间变更：{:?}",
        rec.0.lock().unwrap()
    );

    // 请求参数口径：所有续订请求 timeout_secs 均为钳制后的合法值
    for r in reg.control().recorded_requests() {
        if r.path == "/api/v1/registry/watch" {
            assert!(r.query.unwrap_or_default().contains("timeout_secs=1"));
        }
    }
    session.stop();
    client.close().await;
}

// ============================================================================
// K5：配置读取与轮询（整读/单键/404 透传/429 退避消化/超限末错/poll 首回调+去重+停止）
// ============================================================================

struct PollCollector(Mutex<Vec<NamespaceValues>>);

impl ConfigPollCallback for PollCollector {
    fn on_change(&self, _ns: &str, values: &NamespaceValues) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(values.clone());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn k5_config_read_rate_limit_and_poll_against_mock_config() {
    let cfg = MockConfigServer::start().await;
    cfg.control()
        .set_value("app", "timeout", json!({"ms": 500}));
    cfg.control().set_value("app", "flag", json!(true));
    let settings = base_builder(cfg.base_url(), cfg.base_url(), cfg.base_url())
        .build()
        .unwrap();
    let client = VeloxClient::new(settings).unwrap();

    let all = client.get_config("app").await.unwrap();
    assert_eq!(all.get("timeout"), Some(&json!({"ms": 500})));
    assert_eq!(
        client.get_config_key("app", "flag").await.unwrap(),
        json!(true)
    );
    assert!(matches!(
        client.get_config_key("app", "missing").await,
        Err(VeloxError::Api { ref code, status: 404, .. }) if code == "config_not_found"
    ));

    // 429 ×2 → 退避消化成功（共 3 次请求）
    let before = cfg.control().request_count();
    cfg.control().fail_next_429(2);
    assert_eq!(
        client.get_config_key("app", "flag").await.unwrap(),
        json!(true)
    );
    assert_eq!(cfg.control().request_count() - before, 3);

    // 429 ×10 → 默认 5 次后返回最后一个错误（不无限重试）
    let before = cfg.control().request_count();
    cfg.control().fail_next_429(10);
    assert!(matches!(
        client.get_config("app").await,
        Err(VeloxError::Api { ref code, status: 429, .. }) if code == "too_many_requests"
    ));
    assert_eq!(cfg.control().request_count() - before, 5);
    cfg.control().fail_next_429(0);

    // poll：首次立即回调 → 相同值不重复 → 变更才回调 → stop 后不再请求
    let col = Arc::new(PollCollector(Mutex::new(Vec::new())));
    let handle = client
        .config_poll("app", Duration::from_millis(100), col.clone())
        .unwrap();
    let c = Arc::clone(&col);
    assert!(wait_until(Duration::from_secs(2), || !c.0.lock().unwrap().is_empty()).await);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(col.0.lock().unwrap().len(), 1, "相同值不重复回调");
    cfg.control().set_value("app", "flag", json!(false));
    let c = Arc::clone(&col);
    assert!(wait_until(Duration::from_secs(2), || c.0.lock().unwrap().len() == 2).await);
    handle.stop();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let stopped_at = cfg.control().request_count();
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(cfg.control().request_count(), stopped_at, "stop 后不再轮询");
    assert!(client
        .config_poll("app", Duration::ZERO, col.clone())
        .is_err());
    client.close().await;
}

// ============================================================================
// K6：Mesh 代理、错误模型与扩展点（路径拼接 / 不自动重试 / Api vs UnknownResponse / header 注入）
// ============================================================================

struct TraceInjector;

impl HeaderInjector for TraceInjector {
    fn inject(&self, ctx: &InjectContext, headers: &mut reqwest::header::HeaderMap) {
        headers.insert(
            "traceparent",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"
                .parse()
                .unwrap(),
        );
        headers.insert("x-inject-target", ctx.target.as_str().parse().unwrap());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn k6_mesh_invoke_error_model_and_header_injection() {
    let mesh = MockMeshServer::start().await;
    mesh.control().set_default_response(MockResponseSpec {
        body: r#"{"hello":"world"}"#.to_string(),
        ..MockResponseSpec::default()
    });
    mesh.control().set_service_response(
        "bad",
        MockResponseSpec {
            status: StatusCode::NOT_FOUND,
            body: r#"{"code":"no_healthy_instance","message":"no healthy instance"}"#.to_string(),
            ..MockResponseSpec::default()
        },
    );
    mesh.control().set_service_response(
        "raw",
        MockResponseSpec {
            status: StatusCode::BAD_GATEWAY,
            content_type: "text/html".to_string(),
            body: "<html>bad gateway</html>".to_string(),
            ..MockResponseSpec::default()
        },
    );
    let settings = base_builder(mesh.base_url(), mesh.base_url(), mesh.base_url())
        .default_header("x-tenant", "t1")
        .build()
        .unwrap();
    let client = VeloxClient::new(settings).unwrap();
    client.set_header_injector(Arc::new(TraceInjector));

    // 路径拼接 + 2xx 透传 + 默认头 + 注入头
    let resp = client
        .mesh_invoke(MeshRequest::get("greeter", "api/v1/hello"))
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.json::<serde_json::Value>().unwrap()["hello"], "world");
    let rec = mesh.control().recorded_requests();
    let first = &rec[0];
    assert_eq!(first.path, "/proxy/greeter/api/v1/hello");
    assert_eq!(
        first.headers.get("x-tenant").map(String::as_str),
        Some("t1")
    );
    assert!(first.headers.contains_key("traceparent"));
    assert_eq!(
        first.headers.get("x-inject-target").map(String::as_str),
        Some("mesh")
    );

    // velox JSON 错误 → Api 稳定 code；且 mesh 调用默认不重试（仅 1 次请求）
    let before = mesh.control().request_count();
    let err = client
        .mesh_invoke(MeshRequest::get("bad", ""))
        .await
        .unwrap_err();
    assert!(
        matches!(err, VeloxError::Api { ref code, status: 404, .. } if code == "no_healthy_instance")
    );
    assert_eq!(
        mesh.control().request_count() - before,
        1,
        "mesh 默认 max_attempts=1"
    );

    // 非 JSON → UnknownResponse 保留状态码
    let err = client
        .mesh_invoke(MeshRequest::get("raw", "x"))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        VeloxError::UnknownResponse {
            status: Some(502),
            ..
        }
    ));

    // 慢 mesh → Transport Timeout（请求超时可配）
    mesh.control().set_service_response(
        "slow",
        MockResponseSpec {
            delay: Duration::from_millis(800),
            ..MockResponseSpec::default()
        },
    );
    let slow_client = VeloxClient::new(
        base_builder(mesh.base_url(), mesh.base_url(), mesh.base_url())
            .request_timeout_ms(200)
            .build()
            .unwrap(),
    )
    .unwrap();
    let err = slow_client
        .mesh_invoke(MeshRequest::get("slow", ""))
        .await
        .unwrap_err();
    assert!(matches!(err, VeloxError::Transport { .. }), "{err:?}");
    client.close().await;
    slow_client.close().await;
}
