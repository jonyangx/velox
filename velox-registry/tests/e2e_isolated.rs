//! velox-registry 子系统级隔离 E2E 测试套件（BRD-006：R1–R5）。
//!
//! 隔离边界：
//! - 零外部真实子系统依赖；
//! - `velox-common` 日志组件经 `velox_common::test_support` 内存假 sink 接缝隔离并断言日志埋点；
//! - 快照持久化经 UUID 临时目录隔离并支持写穿失败注入（`persist_failed`）；
//! - 主力测试采用进程内真端口 `127.0.0.1:0`（R1–R4），进程生命周期（配置/env/fail-fast/信号退出）补充真实 binary 子进程测试（R5）。

use std::collections::{BTreeMap, HashMap};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

use velox_common::test_support::{
    capture_logs_async, init_test_tracing, pick_free_port, ChildGuard, TempDirGuard,
};
use velox_registry::api::{self, AppState};
use velox_registry::config::Config;
use velox_registry::init_persistence;
use velox_registry::registry::{now_epoch, Registry};
use velox_registry::store::{PersistedInstance, RegistrySnapshot, SharedStore, SnapshotStore};

struct InProcessRegistry {
    base_url: String,
    registry: Arc<Registry>,
    shutdown_tx: watch::Sender<bool>,
    server_stop: Option<oneshot::Sender<()>>,
}

impl Drop for InProcessRegistry {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(tx) = self.server_stop.take() {
            let _ = tx.send(());
        }
    }
}

async fn spawn_in_process_registry(
    registry: Arc<Registry>,
    store: Option<SharedStore>,
) -> InProcessRegistry {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let app = api::router(Arc::new(AppState {
        registry: Arc::clone(&registry),
        store,
        shutdown: shutdown_rx,
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0 失败");
    let addr = listener.local_addr().expect("读取 local_addr 失败");
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await;
    });
    InProcessRegistry {
        base_url: format!("http://{addr}"),
        registry,
        shutdown_tx,
        server_stop: Some(stop_tx),
    }
}

fn http_client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(10))
        .no_proxy()
        .build()
        .expect("构建 reqwest 客户端失败")
}

// ============================================================================
// R1：全量 7 端点 HTTP 契约（真端口 127.0.0.1:0）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r1_all_seven_endpoints_contract_over_loopback() {
    init_test_tracing();
    let srv =
        spawn_in_process_registry(Arc::new(Registry::new(Duration::from_secs(30))), None).await;
    let client = http_client();
    let base = &srv.base_url;

    // 1. GET /healthz
    let health: Value = client
        .get(format!("{base}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        health,
        json!({ "status": "ok", "service": "velox-registry" })
    );

    // 2. POST /api/v1/registry/services/{name}/instances
    let reg_resp = client
        .post(format!(
            "{base}/api/v1/registry/services/order-svc/instances"
        ))
        .json(&json!({
            "address": "10.0.0.11",
            "port": 9001,
            "metadata": { "version": "1.2.0", "zone": "az1" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_resp.status(), StatusCode::OK);
    let inst: Value = reg_resp.json().await.unwrap();
    let id = inst["id"].as_str().unwrap().to_string();
    assert_eq!(inst["service"], "order-svc");
    assert_eq!(inst["address"], "10.0.0.11");
    assert_eq!(inst["port"], 9001);
    assert_eq!(inst["metadata"]["zone"], "az1");
    assert_eq!(inst["healthy"], true);

    // 3. GET /api/v1/registry/services
    let services: Vec<String> = client
        .get(format!("{base}/api/v1/registry/services"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(services, vec!["order-svc"]);

    // 4. GET /api/v1/registry/services/{name}/instances(?healthy=true)
    let list_all: Vec<Value> = client
        .get(format!(
            "{base}/api/v1/registry/services/order-svc/instances"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_all.len(), 1);

    let list_healthy: Vec<Value> = client
        .get(format!(
            "{base}/api/v1/registry/services/order-svc/instances?healthy=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_healthy.len(), 1);

    // 未知服务 → 404 service_not_found
    let missing_svc = client
        .get(format!("{base}/api/v1/registry/services/unknown/instances"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_svc.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        missing_svc.json::<Value>().await.unwrap()["code"],
        "service_not_found"
    );

    // 5. PUT .../heartbeat
    let hb = client
        .put(format!(
            "{base}/api/v1/registry/services/order-svc/instances/{id}/heartbeat"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(hb.status(), StatusCode::OK);
    assert_eq!(hb.json::<Value>().await.unwrap(), json!({ "ok": true }));

    // 6. GET /api/v1/registry/watch
    let watch_resp: Value = client
        .get(format!("{base}/api/v1/registry/watch"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(watch_resp["index"].as_u64().unwrap() >= 1);
    assert_eq!(
        watch_resp["services"]["order-svc"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 存在服务下的未知实例心跳 → 404 instance_not_found
    let hb_missing = client
        .put(format!(
            "{base}/api/v1/registry/services/order-svc/instances/{}/heartbeat",
            Uuid::new_v4()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(hb_missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        hb_missing.json::<Value>().await.unwrap()["code"],
        "instance_not_found"
    );

    // 存在服务下的未知实例注销 → 404 instance_not_found
    let del_unknown = client
        .delete(format!(
            "{base}/api/v1/registry/services/order-svc/instances/{}",
            Uuid::new_v4()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del_unknown.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        del_unknown.json::<Value>().await.unwrap()["code"],
        "instance_not_found"
    );

    // 7. DELETE .../instances/{id} + 重复注销（唯一实例清空后服务移除，返回 404 service_not_found）
    let del = client
        .delete(format!(
            "{base}/api/v1/registry/services/order-svc/instances/{id}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    assert_eq!(del.json::<Value>().await.unwrap(), json!({ "ok": true }));

    let del_again = client
        .delete(format!(
            "{base}/api/v1/registry/services/order-svc/instances/{id}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del_again.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        del_again.json::<Value>().await.unwrap()["code"],
        "service_not_found"
    );

    // 唯一实例注销后服务已清空，再心跳返回 404 service_not_found
    let hb_after_empty = client
        .put(format!(
            "{base}/api/v1/registry/services/order-svc/instances/{id}/heartbeat"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(hb_after_empty.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        hb_after_empty.json::<Value>().await.unwrap()["code"],
        "service_not_found"
    );
}

// ============================================================================
// R2：实例生命周期与 TTL 状态机（短 TTL 续约 / 过期过滤 / sweep 剔除）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_lifecycle_heartbeat_ttl_expiry_and_sweep() {
    init_test_tracing();
    // 短 TTL = 250ms，避免测试长等待
    let srv =
        spawn_in_process_registry(Arc::new(Registry::new(Duration::from_millis(250))), None).await;
    let client = http_client();
    let base = &srv.base_url;

    let a: Value = client
        .post(format!("{base}/api/v1/registry/services/pay/instances"))
        .json(&json!({ "address": "10.0.0.1", "port": 9001 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let b: Value = client
        .post(format!("{base}/api/v1/registry/services/pay/instances"))
        .json(&json!({ "address": "10.0.0.2", "port": 9002 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_a = a["id"].as_str().unwrap().to_string();
    let id_b = b["id"].as_str().unwrap().to_string();

    // 150ms 时仅续约 A，不续约 B；再过 160ms（B 已超时 > 250ms，A 仍在 TTL 内）
    tokio::time::sleep(Duration::from_millis(150)).await;
    let hb_a = client
        .put(format!(
            "{base}/api/v1/registry/services/pay/instances/{id_a}/heartbeat"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(hb_a.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(160)).await;

    // ?healthy=true 仅返回 A
    let healthy: Vec<Value> = client
        .get(format!(
            "{base}/api/v1/registry/services/pay/instances?healthy=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(healthy.len(), 1);
    assert_eq!(healthy[0]["id"], id_a);

    // 触发 sweep_expired：仅剔除 B，保留 A
    let removed = srv.registry.sweep_expired();
    assert_eq!(removed, 1);

    // 对已被剔除的 B 发心跳 → 404 instance_not_found
    let hb_b = client
        .put(format!(
            "{base}/api/v1/registry/services/pay/instances/{id_b}/heartbeat"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(hb_b.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        hb_b.json::<Value>().await.unwrap()["code"],
        "instance_not_found"
    );
}

// ============================================================================
// R3：Watch 长轮询四分支 + 参数校验 + 并发多订阅者唤醒 + 优雅关停唤醒
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_watch_four_branches_validation_fanout_and_shutdown_wakeup() {
    init_test_tracing();
    let srv =
        spawn_in_process_registry(Arc::new(Registry::new(Duration::from_secs(30))), None).await;
    let client = http_client();
    let base = &srv.base_url;

    // 分支 1：缺省 index 立即返回（version=0）
    let first: Value = client
        .get(format!("{base}/api/v1/registry/watch"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["index"], 0);

    // 参数校验：非法 timeout_secs / 非数字 index → 400 invalid_parameter
    for bad in [
        "/api/v1/registry/watch?timeout_secs=0",
        "/api/v1/registry/watch?timeout_secs=301",
        "/api/v1/registry/watch?index=notanumber",
    ] {
        let resp = client.get(format!("{base}{bad}")).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(
            resp.json::<Value>().await.unwrap()["code"],
            "invalid_parameter",
            "{bad}"
        );
    }

    // 分支 2：相等 index=0 并发挂起两路 watch，由注册变更即时唤醒
    let w1 = {
        let c = client.clone();
        let u = format!("{base}/api/v1/registry/watch?index=0&timeout_secs=10");
        tokio::spawn(async move {
            c.get(u)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    let w2 = {
        let c = client.clone();
        let u = format!("{base}/api/v1/registry/watch?index=0&timeout_secs=10");
        tokio::spawn(async move {
            c.get(u)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    tokio::time::sleep(Duration::from_millis(60)).await;

    let started = Instant::now();
    client
        .post(format!(
            "{base}/api/v1/registry/services/watch-svc/instances"
        ))
        .json(&json!({ "address": "127.0.0.1", "port": 9100 }))
        .send()
        .await
        .unwrap();

    let (r1, r2) = tokio::join!(w1, w2);
    let r1 = r1.unwrap();
    let r2 = r2.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "变更应即时唤醒挂起 watch"
    );
    assert_eq!(r1["index"], 1);
    assert_eq!(r2["index"], 1);
    assert_eq!(r1["services"]["watch-svc"].as_array().unwrap().len(), 1);

    // 分支 3：过期 index=0 与过大 index=999 均立即返回并以响应 index=1 纠正
    for stale_idx in [0u64, 999u64] {
        let t0 = Instant::now();
        let resp: Value = client
            .get(format!(
                "{base}/api/v1/registry/watch?index={stale_idx}&timeout_secs=10"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["index"], 1);
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    // 分支 4：相等 index=1 无变更 → timeout_secs=1 超时返回 200 空转
    let t_timeout = Instant::now();
    let timed_out = client
        .get(format!(
            "{base}/api/v1/registry/watch?index=1&timeout_secs=1"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(timed_out.status(), StatusCode::OK);
    let timed_out_json: Value = timed_out.json().await.unwrap();
    assert_eq!(timed_out_json["index"], 1);
    assert!(t_timeout.elapsed() >= Duration::from_millis(900));

    // 优雅关停唤醒挂起中的 watch（不等 30s 超时）
    let w_shutdown = {
        let c = client.clone();
        let u = format!("{base}/api/v1/registry/watch?index=1&timeout_secs=30");
        tokio::spawn(async move { c.get(u).send().await.unwrap() })
    };
    tokio::time::sleep(Duration::from_millis(60)).await;
    let t_sd = Instant::now();
    let _ = srv.shutdown_tx.send(true);
    let resp_sd = w_shutdown.await.unwrap();
    assert_eq!(resp_sd.status(), StatusCode::OK);
    assert!(t_sd.elapsed() < Duration::from_secs(2));
}

// ============================================================================
// R4：快照持久化、写穿故障注入（persist_failed）、重启恢复与损坏跳过、enabled=false 逃生门
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r4_persistence_write_through_fault_recovery_and_escape_hatch() {
    init_test_tracing();
    let client = http_client();
    let dir = TempDirGuard::new("velox-registry-e2e-r4").unwrap();
    let store = Arc::new(SnapshotStore::open(dir.path()).unwrap());
    let srv = spawn_in_process_registry(
        Arc::new(Registry::new(Duration::from_secs(30))),
        Some(Arc::clone(&store)),
    )
    .await;

    // ① 正常注册即写穿落盘
    let resp = client
        .post(format!(
            "{}/api/v1/registry/services/persist-svc/instances",
            srv.base_url
        ))
        .json(&json!({ "address": "10.0.1.1", "port": 8080 }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        store.snapshot_path().exists(),
        "注册成功必须写穿生成快照文件"
    );

    // ② 写穿故障注入：用同名目录占用 registry-state.json.tmp，使 File::create 必然失败 → 500 persist_failed
    let tmp_blocker = dir.path().join("registry").join("registry-state.json.tmp");
    std::fs::create_dir_all(&tmp_blocker).unwrap();

    let (fault_resp, logs) = capture_logs_async(async {
        client
            .post(format!(
                "{}/api/v1/registry/services/persist-svc/instances",
                srv.base_url
            ))
            .json(&json!({ "address": "10.0.1.2", "port": 8081 }))
            .send()
            .await
            .unwrap()
    })
    .await;
    assert_eq!(fault_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let fault_body: Value = fault_resp.json().await.unwrap();
    assert_eq!(fault_body["code"], "persist_failed");
    assert!(
        !fault_body["message"]
            .as_str()
            .unwrap_or("")
            .contains("registry-state.json.tmp"),
        "对外错误响应不应泄露内部文件路径：{fault_body}"
    );
    // 清理故障阻塞后恢复正常写入
    std::fs::remove_dir_all(&tmp_blocker).unwrap();
    let _ = logs; // HTTP handler 运行在独立 server task，日志通过全局兜底/内存验证见下方损坏恢复

    // ③ 重启恢复：构造 1 条鲜活实例 + 1 条过期实例的快照，验证 init_persistence 精确过滤
    let restore_dir = TempDirGuard::new("velox-registry-e2e-r4-restore").unwrap();
    let restore_store = SnapshotStore::open(restore_dir.path()).unwrap();
    let now = now_epoch();
    let live_id = Uuid::new_v4();
    let expired_id = Uuid::new_v4();
    let snap = RegistrySnapshot {
        format_version: 1,
        saved_at_epoch: now,
        services: BTreeMap::from([(
            "svc-restore".to_string(),
            vec![
                PersistedInstance {
                    id: live_id,
                    address: "10.0.2.1".to_string(),
                    port: 9001,
                    metadata: HashMap::new(),
                    last_heartbeat_epoch: now,
                    draining: false,
                },
                PersistedInstance {
                    id: expired_id,
                    address: "10.0.2.2".to_string(),
                    port: 9002,
                    metadata: HashMap::new(),
                    last_heartbeat_epoch: now.saturating_sub(120),
                    draining: false,
                },
            ],
        )]),
    };
    restore_store.flush(|| snap.clone()).await.unwrap();

    let mut cfg = Config::default();
    cfg.registry.heartbeat_ttl_secs = 30;
    cfg.persistence.enabled = true;
    cfg.persistence.data_dir = restore_dir.path().display().to_string();
    let boot = init_persistence(&cfg).unwrap();
    assert_eq!(boot.restored_instances, 1);
    assert_eq!(boot.dropped_expired, 1);

    let srv_restored = spawn_in_process_registry(boot.registry, boot.store).await;
    let recovered: Vec<Value> = client
        .get(format!(
            "{}/api/v1/registry/services/svc-restore/instances",
            srv_restored.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0]["id"], live_id.to_string());

    // ④ 损坏快照跳过并经内存假 sink 断言 WARN 日志
    let corrupt_dir = TempDirGuard::new("velox-registry-e2e-r4-corrupt").unwrap();
    let reg_subdir = corrupt_dir.path().join("registry");
    std::fs::create_dir_all(&reg_subdir).unwrap();
    std::fs::write(reg_subdir.join("registry-state.json"), "{broken-snapshot").unwrap();
    let mut cfg_corrupt = Config::default();
    cfg_corrupt.persistence.enabled = true;
    cfg_corrupt.persistence.data_dir = corrupt_dir.path().display().to_string();
    let (boot_corrupt, corrupt_logs) =
        capture_logs_async(async move { init_persistence(&cfg_corrupt).unwrap() }).await;
    assert_eq!(boot_corrupt.skipped, 1);
    assert_eq!(boot_corrupt.restored_instances, 0);
    assert!(
        corrupt_logs.iter().any(|l| l.contains("持久化快照损坏")),
        "内存 fake sink 应捕获损坏跳过 WARN：{corrupt_logs:?}"
    );

    // ⑤ persistence.enabled = false 逃生门：即使磁盘存在快照也不加载
    let mut cfg_off = Config::default();
    cfg_off.persistence.enabled = false;
    cfg_off.persistence.data_dir = restore_dir.path().display().to_string();
    let boot_off = init_persistence(&cfg_off).unwrap();
    assert!(boot_off.store.is_none());
    assert_eq!(boot_off.restored_instances, 0);
}

// ============================================================================
// R5：进程生命周期黑盒补充（真实 binary + ENV 覆盖 + fail-fast + 优雅退出）
// ============================================================================

#[tokio::test]
async fn r5_subprocess_config_fail_fast_env_override_and_graceful_shutdown() {
    let bin = env!("CARGO_BIN_EXE_velox-registry");
    let dir = TempDirGuard::new("velox-registry-e2e-r5").unwrap();

    // ① 跨项校验 fail-fast：flush_interval_secs >= heartbeat_ttl_secs
    let bad_cfg = dir.path().join("bad.toml");
    std::fs::write(
        &bad_cfg,
        "[registry]\nheartbeat_ttl_secs = 10\nsweep_interval_secs = 2\n\n[persistence]\nenabled = true\nflush_interval_secs = 10\n",
    )
    .unwrap();
    let out_bad = Command::new(bin)
        .arg(&bad_cfg)
        .env_remove("VELOX_REGISTRY__PERSISTENCE__ENABLED")
        .env_remove("VELOX_REGISTRY__PERSISTENCE__FLUSH_INTERVAL_SECS")
        .env_remove("VELOX_REGISTRY__REGISTRY__HEARTBEAT_TTL_SECS")
        .env_remove("VELOX_REGISTRY__LOG__LEVEL")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-registry 失败");
    assert!(!out_bad.status.success(), "flush >= ttl 应启动 fail-fast");
    let stderr_bad = String::from_utf8_lossy(&out_bad.stderr);
    assert!(
        stderr_bad.contains("flush_interval_secs"),
        "stderr 应包含配置项名：{stderr_bad}"
    );

    // ② 非法日志级别 fail-fast
    let out_bad_log = Command::new(bin)
        .env("VELOX_REGISTRY__LOG__LEVEL", "bad_level")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-registry 失败");
    assert!(
        !out_bad_log.status.success(),
        "非法日志级别应启动 fail-fast"
    );

    // ③ 正常启动 + ENV 覆盖 + 注册 + SIGINT 优雅退出并落盘
    let port = pick_free_port();
    let data_dir = dir.path().join("data");
    let log_dir = dir.path().join("logs");
    let mut child = ChildGuard::new(
        Command::new(bin)
            .env("VELOX_REGISTRY__SERVER__ADDR", format!("127.0.0.1:{port}"))
            .env("VELOX_REGISTRY__REGISTRY__HEARTBEAT_TTL_SECS", "30")
            .env("VELOX_REGISTRY__REGISTRY__SWEEP_INTERVAL_SECS", "5")
            .env("VELOX_REGISTRY__PERSISTENCE__ENABLED", "true")
            .env("VELOX_REGISTRY__PERSISTENCE__DATA_DIR", &data_dir)
            .env("VELOX_REGISTRY__PERSISTENCE__FLUSH_INTERVAL_SECS", "5")
            .env("VELOX_REGISTRY__LOG__DIR", &log_dir)
            .env("VELOX_REGISTRY__LOG__LEVEL", "warn")
            .env_remove("RUST_LOG")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("启动 velox-registry 失败"),
    );

    let client = http_client();
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < deadline {
        if let Ok(Some(st)) = child.try_wait() {
            panic!("velox-registry 子进程提前退出：{st}");
        }
        if let Ok(resp) = client.get(format!("{base}/healthz")).send().await {
            if resp.status() == StatusCode::OK {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "velox-registry 未在超时前就绪");

    let reg = client
        .post(format!(
            "{base}/api/v1/registry/services/boot-svc/instances"
        ))
        .json(&json!({ "address": "127.0.0.1", "port": 9999 }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg.status(), StatusCode::OK);

    // SIGINT 优雅退出
    let exited = child
        .sigint_and_wait(Duration::from_secs(5))
        .await
        .expect("velox-registry 收到 SIGINT 后未在 5s 内优雅退出");
    assert!(
        exited.success(),
        "velox-registry 收到 SIGINT 应以 0 码优雅退出：{exited:?}"
    );
    assert!(
        data_dir
            .join("registry")
            .join("registry-state.json")
            .exists(),
        "优雅退出后持久化快照文件应存在"
    );
}

// ============================================================================
// R6：Prometheus /metrics 抓取与 W3C traceparent / x-request-id 响应头（TC-3.1）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_prometheus_metrics_and_traceparent_headers() {
    use velox_common::metrics::PROMETHEUS_CONTENT_TYPE;
    use velox_common::trace::{parse_traceparent, REQUEST_ID_HEADER, TRACEPARENT_HEADER};

    init_test_tracing();
    let client = http_client();
    let dir = TempDirGuard::new("velox-registry-e2e-r6").unwrap();
    let store = Arc::new(SnapshotStore::open(dir.path()).unwrap());
    let srv = spawn_in_process_registry(
        Arc::new(Registry::new(Duration::from_secs(30))),
        Some(Arc::clone(&store)),
    )
    .await;
    let base = &srv.base_url;

    let fetch_metrics = |base_url: String, c: Client| async move {
        let resp = c
            .get(format!("{base_url}/metrics"))
            .send()
            .await
            .expect("GET /metrics 失败");
        assert_eq!(resp.status(), StatusCode::OK);
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            ct.starts_with("text/plain; version=0.0.4") && ct == PROMETHEUS_CONTENT_TYPE,
            "unexpected content-type: {ct}"
        );
        resp.text().await.expect("读取 /metrics 响应体失败")
    };

    // ① 注册 2 个实例（A/B），验证服务与健康实例指标及 HTTP RED 指标
    for (addr, port) in [("10.0.6.1", 9001u16), ("10.0.6.2", 9002u16)] {
        let r = client
            .post(format!("{base}/api/v1/registry/services/obs-svc/instances"))
            .json(&json!({ "address": addr, "port": port }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    let body = fetch_metrics(base.clone(), client.clone()).await;
    assert!(
        body.lines().any(|l| l == "velox_registry_services_total 1"),
        "expected services_total=1:\n{body}"
    );
    assert!(
        body.lines()
            .any(|l| l == r#"velox_registry_instances_total{healthy="true"} 2"#),
        "expected healthy instances=2:\n{body}"
    );
    assert!(
        body.lines()
            .any(|l| l == r#"velox_registry_instances_total{healthy="false"} 0"#),
        "expected unhealthy instances=0:\n{body}"
    );
    assert!(
        body.lines().any(|l| {
            l == r#"velox_registry_http_requests_total{endpoint="instances",status_class="2xx"} 2"#
        }),
        "expected RED counter for instances:\n{body}"
    );
    assert!(
        body.contains(
            r#"velox_registry_http_request_duration_seconds_bucket{endpoint="instances""#
        ),
        "expected RED histogram for instances:\n{body}"
    );

    // ② 挂起 watch 期间 active_connections == 1；注册新实例唤醒后归 0
    let cur_index = srv.registry.version();
    let watch_handle = {
        let c = client.clone();
        let url = format!("{base}/api/v1/registry/watch?index={cur_index}&timeout_secs=10");
        tokio::spawn(async move {
            let resp = c.get(url).send().await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            resp.json::<Value>().await.unwrap()
        })
    };

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_active = false;
    while Instant::now() < deadline {
        let snap = fetch_metrics(base.clone(), client.clone()).await;
        if snap
            .lines()
            .any(|l| l == "velox_registry_watch_active_connections 1")
        {
            saw_active = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        saw_active,
        "挂起 watch 期间未观测到 active_connections == 1"
    );

    // 注册实例 C 唤醒挂起的 watch
    let wake_resp = client
        .post(format!("{base}/api/v1/registry/services/obs-svc/instances"))
        .json(&json!({ "address": "10.0.6.3", "port": 9003 }))
        .send()
        .await
        .unwrap();
    assert_eq!(wake_resp.status(), StatusCode::OK);

    let watch_json = tokio::time::timeout(Duration::from_secs(2), watch_handle)
        .await
        .expect("watch 应在 2s 内被唤醒")
        .expect("watch task 失败");
    assert_eq!(watch_json["index"], cur_index + 1);

    let after_wake = fetch_metrics(base.clone(), client.clone()).await;
    assert!(
        after_wake
            .lines()
            .any(|l| l == "velox_registry_watch_active_connections 0"),
        "watch 唤醒后 active_connections 应归 0:\n{after_wake}"
    );

    // ③ 阻塞 .tmp 触发写穿 500 persist_failed，断言 persist_failures_total == 1
    let tmp_blocker = dir.path().join("registry").join("registry-state.json.tmp");
    std::fs::create_dir_all(&tmp_blocker).unwrap();
    let fault_resp = client
        .post(format!("{base}/api/v1/registry/services/obs-svc/instances"))
        .json(&json!({ "address": "10.0.6.4", "port": 9004 }))
        .send()
        .await
        .unwrap();
    assert_eq!(fault_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let fault_body: Value = fault_resp.json().await.unwrap();
    assert_eq!(fault_body["code"], "persist_failed");
    std::fs::remove_dir_all(&tmp_blocker).unwrap();

    let after_fault = fetch_metrics(base.clone(), client.clone()).await;
    assert!(
        after_fault
            .lines()
            .any(|l| l == "velox_registry_persist_failures_total 1"),
        "写穿失败后 persist_failures_total 应为 1:\n{after_fault}"
    );

    // ④ 短 TTL 过期后调 sweep_expired()，断言 expired_swept_total 递增
    let srv_short =
        spawn_in_process_registry(Arc::new(Registry::new(Duration::from_millis(120))), None).await;
    let short_base = &srv_short.base_url;
    for (addr, port) in [("10.0.7.1", 9101u16), ("10.0.7.2", 9102u16)] {
        let r = client
            .post(format!(
                "{short_base}/api/v1/registry/services/exp-svc/instances"
            ))
            .json(&json!({ "address": addr, "port": port }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }
    tokio::time::sleep(Duration::from_millis(180)).await;
    let before_sweep = fetch_metrics(short_base.clone(), client.clone()).await;
    assert!(
        before_sweep
            .lines()
            .any(|l| l == r#"velox_registry_instances_total{healthy="false"} 2"#),
        "过期未剔除前应统计为 unhealthy=2:\n{before_sweep}"
    );
    assert_eq!(srv_short.registry.sweep_expired(), 2);
    let after_sweep = fetch_metrics(short_base.clone(), client.clone()).await;
    assert!(
        after_sweep
            .lines()
            .any(|l| l == "velox_registry_expired_swept_total 2"),
        "sweep 后 expired_swept_total 应递增为 2:\n{after_sweep}"
    );

    // ⑤ W3C traceparent / x-request-id 透传与自动生成
    let incoming_tid = "4bf92f3577b34da6a3ce929d0e0e4736";
    let incoming_parent = "00f067aa0ba902b7";
    let incoming_tp = format!("00-{incoming_tid}-{incoming_parent}-01");
    let incoming_rid = "req-registry-r6-001";

    let traced = client
        .get(format!("{base}/api/v1/registry/services"))
        .header(TRACEPARENT_HEADER, &incoming_tp)
        .header(REQUEST_ID_HEADER, incoming_rid)
        .send()
        .await
        .unwrap();
    assert_eq!(traced.status(), StatusCode::OK);
    let resp_tp = traced
        .headers()
        .get(TRACEPARENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("响应应回写 traceparent");
    let (resp_tid, resp_span, resp_flags) =
        parse_traceparent(resp_tp).expect("响应 traceparent 应合法");
    assert_eq!(
        resp_tid, incoming_tid,
        "响应 traceparent 必须保留同 trace_id"
    );
    assert_ne!(resp_span, incoming_parent, "服务端应生成独立 span_id");
    assert_eq!(resp_flags, 0x01);
    let resp_rid = traced
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("响应应回写 x-request-id");
    assert_eq!(resp_rid, incoming_rid);

    // 不带 traceparent / x-request-id 时自动生成合法 traceparent 且 x-request-id == trace_id
    let untraced = client
        .get(format!("{base}/api/v1/registry/services"))
        .send()
        .await
        .unwrap();
    assert_eq!(untraced.status(), StatusCode::OK);
    let gen_tp = untraced
        .headers()
        .get(TRACEPARENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("缺失入站头时应自动生成 traceparent");
    let (gen_tid, _, gen_flags) =
        parse_traceparent(gen_tp).expect("自动生成的 traceparent 必须符合 W3C 规范");
    assert_eq!(gen_flags, 0x01);
    let gen_rid = untraced
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("缺失入站头时应回写 x-request-id");
    assert_eq!(gen_rid, gen_tid);
}

// ============================================================================
// R7：控制面 API Token 鉴权（WriteOnly / protect_reads / 多 Token 轮换 / fail-fast，TC-3.1）
// ============================================================================

async fn spawn_in_process_registry_with_auth(
    registry: Arc<Registry>,
    store: Option<SharedStore>,
    auth: velox_common::AuthGuard,
) -> InProcessRegistry {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let app = api::router_with_auth(
        Arc::new(AppState {
            registry: Arc::clone(&registry),
            store,
            shutdown: shutdown_rx,
        }),
        auth,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0 失败");
    let addr = listener.local_addr().expect("读取 local_addr 失败");
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await;
    });
    InProcessRegistry {
        base_url: format!("http://{addr}"),
        registry,
        shutdown_tx,
        server_stop: Some(stop_tx),
    }
}

async fn assert_unauthorized(resp: reqwest::Response) {
    use velox_common::trace::{REQUEST_ID_HEADER, TRACEPARENT_HEADER};

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        resp.headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok()),
        Some("Bearer"),
        "401 响应必须携带 WWW-Authenticate: Bearer"
    );
    assert!(
        resp.headers().get(TRACEPARENT_HEADER).is_some(),
        "401 响应必须携带 traceparent"
    );
    assert!(
        resp.headers().get(REQUEST_ID_HEADER).is_some(),
        "401 响应必须携带 x-request-id"
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["code"], "unauthorized");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r7_api_token_auth_write_only_protect_reads_and_fail_fast() {
    use velox_common::auth::VELOX_TOKEN_HEADER;
    use velox_common::{AuthConfig, AuthGuard, AuthScope};

    init_test_tracing();
    let client = http_client();

    // ---- 模式 A：WriteOnly（protect_reads = false），多 Token 平滑轮换 ----
    let cfg_a = AuthConfig {
        enabled: true,
        tokens: vec!["reg-old".to_string(), "reg-new".to_string()],
        protect_reads: false,
    };
    cfg_a.validate().unwrap();
    let srv_a = spawn_in_process_registry_with_auth(
        Arc::new(Registry::new(Duration::from_secs(30))),
        None,
        AuthGuard::from_config(&cfg_a, AuthScope::WriteOnly),
    )
    .await;
    let base_a = &srv_a.base_url;

    // 1. 无 Token / 错 Token 调 POST .../instances → 401 unauthorized + WWW-Authenticate: Bearer
    let no_tok = client
        .post(format!(
            "{base_a}/api/v1/registry/services/auth-svc/instances"
        ))
        .json(&json!({ "address": "10.0.9.1", "port": 9001 }))
        .send()
        .await
        .unwrap();
    assert_unauthorized(no_tok).await;

    let bad_tok = client
        .post(format!(
            "{base_a}/api/v1/registry/services/auth-svc/instances"
        ))
        .header(reqwest::header::AUTHORIZATION, "Bearer wrong-token")
        .json(&json!({ "address": "10.0.9.1", "port": 9001 }))
        .send()
        .await
        .unwrap();
    assert_unauthorized(bad_tok).await;

    // 2. 只读 /services、/watch、/metrics、/healthz 无需 Token 均返回 200
    for path in [
        "/api/v1/registry/services",
        "/api/v1/registry/watch",
        "/metrics",
        "/healthz",
    ] {
        let resp = client.get(format!("{base_a}{path}")).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "WriteOnly 应放行 {path}");
    }

    // 确认 401 请求计入了 HTTP RED 4xx 指标
    let metrics_text = client
        .get(format!("{base_a}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        metrics_text.lines().any(|l| {
            l == r#"velox_registry_http_requests_total{endpoint="instances",status_class="4xx"} 2"#
        }),
        "401 拒绝应记录至 HTTP RED 指标：\n{metrics_text}"
    );

    // 3. 用 Bearer reg-old 注册，验证无 Token 心跳/注销返 401，用 X-Velox-Token: reg-new 心跳与注销均 200
    let reg_ok = client
        .post(format!(
            "{base_a}/api/v1/registry/services/auth-svc/instances"
        ))
        .header(reqwest::header::AUTHORIZATION, "Bearer reg-old")
        .json(&json!({ "address": "10.0.9.1", "port": 9001 }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_ok.status(), StatusCode::OK);
    let inst: Value = reg_ok.json().await.unwrap();
    let id = inst["id"].as_str().unwrap().to_string();

    let hb_no_tok = client
        .put(format!(
            "{base_a}/api/v1/registry/services/auth-svc/instances/{id}/heartbeat"
        ))
        .send()
        .await
        .unwrap();
    assert_unauthorized(hb_no_tok).await;

    let hb_ok = client
        .put(format!(
            "{base_a}/api/v1/registry/services/auth-svc/instances/{id}/heartbeat"
        ))
        .header(VELOX_TOKEN_HEADER, "reg-new")
        .send()
        .await
        .unwrap();
    assert_eq!(hb_ok.status(), StatusCode::OK);

    let del_no_tok = client
        .delete(format!(
            "{base_a}/api/v1/registry/services/auth-svc/instances/{id}"
        ))
        .send()
        .await
        .unwrap();
    assert_unauthorized(del_no_tok).await;

    let del_ok = client
        .delete(format!(
            "{base_a}/api/v1/registry/services/auth-svc/instances/{id}"
        ))
        .header(VELOX_TOKEN_HEADER, "reg-new")
        .send()
        .await
        .unwrap();
    assert_eq!(del_ok.status(), StatusCode::OK);

    // ---- 模式 B：protect_reads = true ----
    let cfg_b = AuthConfig {
        enabled: true,
        tokens: vec!["reg-read-tok".to_string()],
        protect_reads: true,
    };
    cfg_b.validate().unwrap();
    let srv_b = spawn_in_process_registry_with_auth(
        Arc::new(Registry::new(Duration::from_secs(30))),
        None,
        AuthGuard::from_config(&cfg_b, AuthScope::WriteOnly),
    )
    .await;
    let base_b = &srv_b.base_url;

    for path in ["/api/v1/registry/services", "/metrics"] {
        let denied = client.get(format!("{base_b}{path}")).send().await.unwrap();
        assert_unauthorized(denied).await;

        let allowed = client
            .get(format!("{base_b}{path}"))
            .header(reqwest::header::AUTHORIZATION, "Bearer reg-read-tok")
            .send()
            .await
            .unwrap();
        assert_eq!(
            allowed.status(),
            StatusCode::OK,
            "带合法 Token 应放行 {path}"
        );
    }

    // /healthz 始终豁免
    let health = client
        .get(format!("{base_b}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);

    // ---- 子进程 fail-fast：VELOX_REGISTRY__AUTH__ENABLED=true 且无 tokens 非零退出 ----
    let bin = env!("CARGO_BIN_EXE_velox-registry");
    let out = Command::new(bin)
        .env("VELOX_REGISTRY__AUTH__ENABLED", "true")
        .env_remove("VELOX_REGISTRY__AUTH__TOKENS")
        .env_remove("VELOX_REGISTRY__AUTH__PROTECT_READS")
        .env_remove("VELOX_REGISTRY__LOG__LEVEL")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-registry 失败");
    assert!(
        !out.status.success(),
        "auth.enabled=true 且无 tokens 必须非零退出"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("auth.tokens"),
        "fail-fast stderr 应包含 auth.tokens：{stderr}"
    );
}

// ============================================================================
// R8：实例 DRAINING 无损摘流、Watch 唤醒、心跳保活与持久化恢复（TC-1.1）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r8_instance_draining_watch_heartbeat_and_persistence() {
    init_test_tracing();
    let client = http_client();
    let dir = TempDirGuard::new("velox-registry-e2e-r8").unwrap();
    let store = Arc::new(SnapshotStore::open(dir.path()).unwrap());
    let srv = spawn_in_process_registry(
        Arc::new(Registry::new(Duration::from_secs(30))),
        Some(Arc::clone(&store)),
    )
    .await;
    let base = &srv.base_url;

    // 1. 注册实例 → 初始 status="healthy", healthy=true
    let reg_resp = client
        .post(format!(
            "{base}/api/v1/registry/services/drain-svc/instances"
        ))
        .json(&json!({
            "address": "10.0.8.1",
            "port": 9001,
            "metadata": { "zone": "az-a", "version": "v1" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_resp.status(), StatusCode::OK);
    let inst: Value = reg_resp.json().await.unwrap();
    let id = inst["id"].as_str().unwrap().to_string();
    assert_eq!(inst["status"], "healthy");
    assert_eq!(inst["healthy"], true);

    // 2. 挂起 watch，再调用 PUT .../status {"status":"draining"}
    let cur_index = srv.registry.version();
    let watch_handle = {
        let c = client.clone();
        let url = format!("{base}/api/v1/registry/watch?index={cur_index}&timeout_secs=10");
        tokio::spawn(async move {
            let resp = c.get(url).send().await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            resp.json::<Value>().await.unwrap()
        })
    };
    tokio::time::sleep(Duration::from_millis(60)).await;

    let started = Instant::now();
    let drain_resp = client
        .put(format!(
            "{base}/api/v1/registry/services/drain-svc/instances/{id}/status"
        ))
        .json(&json!({ "status": "draining" }))
        .send()
        .await
        .unwrap();
    assert_eq!(drain_resp.status(), StatusCode::OK);
    let drained: Value = drain_resp.json().await.unwrap();
    assert_eq!(drained["id"], id);
    assert_eq!(drained["status"], "draining");
    assert_eq!(drained["healthy"], false);

    // watch 立即唤醒，且健康服务映射不再包含 drain-svc
    let watch_json = tokio::time::timeout(Duration::from_secs(2), watch_handle)
        .await
        .expect("draining 切换应在 2s 内立即唤醒 watch")
        .expect("watch task 失败");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "watch 唤醒耗时过长"
    );
    assert!(watch_json["index"].as_u64().unwrap() > cur_index);
    assert!(
        watch_json["services"].get("drain-svc").is_none(),
        "draining 实例应从 watch 健康快照排除：{watch_json}"
    );

    // ?healthy=true 不含该实例；全量列表仍可见且 status="draining", healthy=false
    let healthy_list: Vec<Value> = client
        .get(format!(
            "{base}/api/v1/registry/services/drain-svc/instances?healthy=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        healthy_list.is_empty(),
        "?healthy=true 不应包含 draining 实例"
    );

    let full_list: Vec<Value> = client
        .get(format!(
            "{base}/api/v1/registry/services/drain-svc/instances"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(full_list.len(), 1);
    assert_eq!(full_list[0]["id"], id);
    assert_eq!(full_list[0]["status"], "draining");
    assert_eq!(full_list[0]["healthy"], false);

    // 3. 发心跳 PUT .../heartbeat → 200 且全量列表仍为 status="draining", healthy=false
    let hb_resp = client
        .put(format!(
            "{base}/api/v1/registry/services/drain-svc/instances/{id}/heartbeat"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(hb_resp.status(), StatusCode::OK);
    let after_hb: Vec<Value> = client
        .get(format!(
            "{base}/api/v1/registry/services/drain-svc/instances"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_hb.len(), 1);
    assert_eq!(after_hb[0]["status"], "draining");
    assert_eq!(after_hb[0]["healthy"], false);

    // 4. 非法状态 {"status":"bogus"} → 400 invalid_parameter
    let bad_resp = client
        .put(format!(
            "{base}/api/v1/registry/services/drain-svc/instances/{id}/status"
        ))
        .json(&json!({ "status": "bogus" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
    let bad_body: Value = bad_resp.json().await.unwrap();
    assert_eq!(bad_body["code"], "invalid_parameter");

    // 5. 重开同一 data_dir 持久化快照恢复 → 实例仍存在且 status="draining", healthy=false
    drop(srv);
    drop(store);

    let mut cfg = Config::default();
    cfg.registry.heartbeat_ttl_secs = 30;
    cfg.persistence.enabled = true;
    cfg.persistence.data_dir = dir.path().display().to_string();
    let boot = init_persistence(&cfg).unwrap();
    assert_eq!(boot.restored_instances, 1);

    let srv_restored = spawn_in_process_registry(boot.registry, boot.store).await;
    let base2 = &srv_restored.base_url;

    let restored_all: Vec<Value> = client
        .get(format!(
            "{base2}/api/v1/registry/services/drain-svc/instances"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restored_all.len(), 1);
    assert_eq!(restored_all[0]["id"], id);
    assert_eq!(restored_all[0]["status"], "draining");
    assert_eq!(restored_all[0]["healthy"], false);

    let restored_healthy: Vec<Value> = client
        .get(format!(
            "{base2}/api/v1/registry/services/drain-svc/instances?healthy=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        restored_healthy.is_empty(),
        "持久化恢复后 draining 实例仍不得出现在 ?healthy=true"
    );

    // 6. 调 PUT .../status {"status":"healthy"} → 恢复 status="healthy", healthy=true 并重现于 ?healthy=true
    let undrain_resp = client
        .put(format!(
            "{base2}/api/v1/registry/services/drain-svc/instances/{id}/status"
        ))
        .json(&json!({ "status": "healthy" }))
        .send()
        .await
        .unwrap();
    assert_eq!(undrain_resp.status(), StatusCode::OK);
    let undrained: Value = undrain_resp.json().await.unwrap();
    assert_eq!(undrained["id"], id);
    assert_eq!(undrained["status"], "healthy");
    assert_eq!(undrained["healthy"], true);

    let recovered_healthy: Vec<Value> = client
        .get(format!(
            "{base2}/api/v1/registry/services/drain-svc/instances?healthy=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recovered_healthy.len(), 1);
    assert_eq!(recovered_healthy[0]["id"], id);
    assert_eq!(recovered_healthy[0]["status"], "healthy");
    assert_eq!(recovered_healthy[0]["healthy"], true);
}
