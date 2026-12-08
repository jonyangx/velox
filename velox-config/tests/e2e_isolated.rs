//! velox-config 子系统级隔离 E2E 测试套件（BRD-006：C1–C5）。
//!
//! 隔离边界：
//! - 零外部真实子系统依赖；
//! - `velox-common` 日志组件经 `velox_common::test_support` 内存假 sink 接缝隔离（零磁盘日志文件）并断言日志埋点；
//! - SQLite / `data_dir` 经 UUID 独立临时目录隔离并支持故障注入；
//! - 主力测试采用进程内真端口 `127.0.0.1:0`（C1–C4），进程生命周期（配置/env/fail-fast/信号退出）补充真实 binary 子进程测试（C5）。

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use reqwest::Client;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, watch};

use velox_common::test_support::{
    build_memory_dispatch, capture_logs_async, init_test_tracing, pick_free_port, ChildGuard,
    TempDirGuard,
};
use velox_config::api::{self, limit_routes};
use velox_config::limit::ConcurrencyLimit;
use velox_config::store::Store;

/// 启动进程内真端口 `velox-config` HTTP 服务（绑定 `127.0.0.1:0`），返回 `(base_url, shutdown_tx)`。
async fn spawn_in_process_config(
    store: Arc<Store>,
    max_concurrent: usize,
) -> (String, oneshot::Sender<()>) {
    let app = api::router(store, max_concurrent);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0 失败");
    let addr = listener.local_addr().expect("读取 local_addr 失败");
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    (format!("http://{addr}"), tx)
}

fn http_client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
        .expect("构建 reqwest 客户端失败")
}

// ============================================================================
// C1：全量接口 CRUD + 契约错误码 + 内存日志假 sink 断言
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c1_full_api_crud_and_error_contract_with_mocked_log_sink() {
    init_test_tracing();
    let dir = TempDirGuard::new("velox-config-e2e-c1").unwrap();
    let store = Arc::new(Store::open(dir.path(), Duration::from_secs(300)).unwrap());
    let (base, shutdown) = spawn_in_process_config(Arc::clone(&store), 10).await;
    let client = http_client();

    // 使用 velox-common 内存日志假 sink 验证日志接缝（不写任何磁盘文件）
    let log_cfg: velox_common::LogConfig = toml::from_str(&format!(
        "dir = \"{}\"\nlevel = \"info\"\n",
        dir.path().join("unused-logs").display()
    ))
    .unwrap();
    let cfg_path = dir.path().join("fake.toml");
    let level =
        velox_common::resolve_level(&log_cfg, Some(&cfg_path), "CONFIG_E2E_ISOLATED_UNUSED")
            .unwrap();
    let (dispatch, log_sink) = build_memory_dispatch(&level);

    // 验证健康检查
    let health: Value = client
        .get(format!("{base}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health, json!({ "status": "ok", "service": "velox-config" }));

    // 初始 namespace 列表为空
    let namespaces: Vec<String> = client
        .get(format!("{base}/api/v1/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(namespaces.is_empty());

    // PUT 多类型值（对象/数组/标量）+ 更新覆盖
    let put_resp = client
        .put(format!("{base}/api/v1/config/svc_b/timeout"))
        .json(&json!({"ms": 1500}))
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);
    assert_eq!(put_resp.json::<Value>().await.unwrap(), json!({"ok": true}));

    let _ = client
        .put(format!("{base}/api/v1/config/svc_a/flags"))
        .json(&json!(["fast", "safe"]))
        .send()
        .await
        .unwrap();
    let _ = client
        .put(format!("{base}/api/v1/config/svc_a/alpha"))
        .json(&json!(42))
        .send()
        .await
        .unwrap();
    // 覆盖更新
    let _ = client
        .put(format!("{base}/api/v1/config/svc_a/alpha"))
        .json(&json!(99))
        .send()
        .await
        .unwrap();

    // GET 单键
    let val: Value = client
        .get(format!("{base}/api/v1/config/svc_a/alpha"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(val, json!(99));

    // GET namespace 整读（按 key 排序）
    let ns_map: Value = client
        .get(format!("{base}/api/v1/config/svc_a"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ns_map, json!({"alpha": 99, "flags": ["fast", "safe"]}));

    // GET namespace 总表（排序）
    let all_ns: Vec<String> = client
        .get(format!("{base}/api/v1/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all_ns, vec!["svc_a", "svc_b"]);

    // DELETE 存在项 + 重复删除 404 + 删光后 namespace 消失 404
    let del_ok = client
        .delete(format!("{base}/api/v1/config/svc_b/timeout"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_ok.status(), StatusCode::OK);
    assert_eq!(del_ok.json::<Value>().await.unwrap(), json!({"ok": true}));

    let del_again = client
        .delete(format!("{base}/api/v1/config/svc_b/timeout"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_again.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        del_again.json::<Value>().await.unwrap()["code"],
        "config_not_found"
    );

    let ns_gone = client
        .get(format!("{base}/api/v1/config/svc_b"))
        .send()
        .await
        .unwrap();
    assert_eq!(ns_gone.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        ns_gone.json::<Value>().await.unwrap()["code"],
        "config_not_found"
    );

    // 非法 namespace → 400 invalid_namespace；非法 JSON body → 4xx
    let bad_ns = client
        .put(format!("{base}/api/v1/config/bad$ns/k1"))
        .json(&json!(1))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ns.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_ns.json::<Value>().await.unwrap()["code"],
        "invalid_namespace"
    );

    let bad_json = client
        .put(format!("{base}/api/v1/config/svc_a/bad"))
        .header("content-type", "application/json")
        .body("{not-json")
        .send()
        .await
        .unwrap();
    assert!(bad_json.status().is_client_error());

    // 在内存日志假 sink 下验证 Store 写/删发出预期 INFO 日志且未创建磁盘日志目录
    tracing::instrument::WithSubscriber::with_subscriber(
        async {
            store.put("log_ns", "k", json!("v")).await.unwrap();
            let _ = store.delete("log_ns", "k").await.unwrap();
        },
        dispatch,
    )
    .await;
    assert!(
        log_sink.contains("config written"),
        "内存 fake sink 应捕获写日志：{:?}",
        log_sink.lines()
    );
    assert!(
        log_sink.contains("config deleted"),
        "内存 fake sink 应捕获删日志：{:?}",
        log_sink.lines()
    );
    assert!(
        !dir.path().join("unused-logs").exists(),
        "使用内存 fake sink 时不得创建磁盘日志目录"
    );

    let _ = shutdown.send(());
}

// ============================================================================
// C2：缓存一致性流程（TTL 命中 / 写驱逐 / ttl_secs=0 禁用）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c2_cache_ttl_hit_write_eviction_and_zero_ttl_disabled() {
    init_test_tracing();
    let client = http_client();

    // 场景 A：TTL=60s → 回填缓存 → 直连 SQLite 篡改绕过缓存 → 命中旧缓存 → PUT 驱逐后读己之写
    let dir_a = TempDirGuard::new("velox-config-e2e-c2a").unwrap();
    let store_a = Arc::new(Store::open(dir_a.path(), Duration::from_secs(60)).unwrap());
    let (base_a, shutdown_a) = spawn_in_process_config(Arc::clone(&store_a), 10).await;

    client
        .put(format!("{base_a}/api/v1/config/cache_ns/k1"))
        .json(&json!("v1"))
        .send()
        .await
        .unwrap();
    // 读一次回填缓存
    let v1: Value = client
        .get(format!("{base_a}/api/v1/config/cache_ns/k1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v1, json!("v1"));

    // 绕过 Store 直接修改底层 SQLite（验证缓存确实生效）
    {
        let conn = rusqlite::Connection::open(dir_a.path().join("velox-config.db")).unwrap();
        conn.execute(
            "UPDATE config SET value = '\"tampered\"' WHERE namespace = 'cache_ns' AND key = 'k1'",
            [],
        )
        .unwrap();
    }
    let cached: Value = client
        .get(format!("{base_a}/api/v1/config/cache_ns/k1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cached, json!("v1"), "TTL 内应命中缓存快照");

    // 写路径主动驱逐缓存，读己之写立即生效
    client
        .put(format!("{base_a}/api/v1/config/cache_ns/k1"))
        .json(&json!("v2"))
        .send()
        .await
        .unwrap();
    let fresh: Value = client
        .get(format!("{base_a}/api/v1/config/cache_ns/k1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fresh, json!("v2"), "PUT 后应即时驱逐缓存");
    let _ = shutdown_a.send(());

    // 场景 B：ttl_secs = 0 禁用缓存，每次读取直达 SQLite
    let dir_b = TempDirGuard::new("velox-config-e2e-c2b").unwrap();
    let store_b = Arc::new(Store::open(dir_b.path(), Duration::ZERO).unwrap());
    let (base_b, shutdown_b) = spawn_in_process_config(Arc::clone(&store_b), 10).await;

    client
        .put(format!("{base_b}/api/v1/config/nocache/k1"))
        .json(&json!("init"))
        .send()
        .await
        .unwrap();
    let _ = client
        .get(format!("{base_b}/api/v1/config/nocache/k1"))
        .send()
        .await
        .unwrap();
    {
        let conn = rusqlite::Connection::open(dir_b.path().join("velox-config.db")).unwrap();
        conn.execute(
            "UPDATE config SET value = '\"direct-db\"' WHERE namespace = 'nocache' AND key = 'k1'",
            [],
        )
        .unwrap();
    }
    let direct: Value = client
        .get(format!("{base_b}/api/v1/config/nocache/k1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(direct, json!("direct-db"), "ttl=0 时禁用缓存并直读 DB");
    let _ = shutdown_b.send(());
}

// ============================================================================
// C3：并发限流流程（429 too_many_requests + Retry-After + healthz 豁免 + 恢复）
// ============================================================================

#[derive(Clone)]
struct SlowLatch {
    entered_tx: mpsc::Sender<()>,
    release_rx: watch::Receiver<bool>,
}

async fn held_business_route(State(latch): State<SlowLatch>) -> Json<Value> {
    let _ = latch.entered_tx.send(()).await;
    let mut rx = latch.release_rx.clone();
    while !*rx.borrow_and_update() {
        if rx.changed().await.is_err() {
            break;
        }
    }
    Json(json!({ "ok": true }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c3_concurrency_limit_429_healthz_exempt_and_recovery() {
    init_test_tracing();
    let (entered_tx, mut entered_rx) = mpsc::channel(8);
    let (release_tx, release_rx) = watch::channel(false);
    let latch = SlowLatch {
        entered_tx,
        release_rx,
    };

    // 使用生产同一 limit_routes 装配（max = 2）+ /healthz 豁免路由挂在真端口
    let limit = ConcurrencyLimit::new(2);
    let app = limit_routes(
        limit,
        Router::new().route("/api/v1/config/slow/k", get(held_business_route)),
    )
    .route(
        "/healthz",
        get(|| async { Json(json!({ "status": "ok", "service": "velox-config" })) }),
    )
    .with_state(latch);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await;
    });
    let base = format!("http://{addr}");
    let client = http_client();

    // 占满 2 个并发名额
    let c1 = client.clone();
    let url = format!("{base}/api/v1/config/slow/k");
    let u1 = url.clone();
    let t1 = tokio::spawn(async move { c1.get(u1).send().await.unwrap().status() });
    let c2 = client.clone();
    let u2 = url.clone();
    let t2 = tokio::spawn(async move { c2.get(u2).send().await.unwrap().status() });
    entered_rx.recv().await.unwrap();
    entered_rx.recv().await.unwrap();

    // 第 3 个并发业务请求应确定性返回 429 too_many_requests + Retry-After: 1
    let rejected = client.get(&url).send().await.unwrap();
    assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        rejected
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
    let err_body: Value = rejected.json().await.unwrap();
    assert_eq!(err_body["code"], "too_many_requests");
    assert!(
        err_body["message"].as_str().unwrap_or("").contains('2'),
        "message 应含并发上限 2：{err_body}"
    );

    // 饱和期间 /healthz 豁免限流，仍返回 200
    let health = client.get(format!("{base}/healthz")).send().await.unwrap();
    assert_eq!(health.status(), StatusCode::OK);

    // 放行在途请求，验证恢复正常 200
    let _ = release_tx.send(true);
    assert_eq!(t1.await.unwrap(), StatusCode::OK);
    assert_eq!(t2.await.unwrap(), StatusCode::OK);

    let after = client.get(&url).send().await.unwrap();
    assert_eq!(after.status(), StatusCode::OK);

    let _ = shutdown_tx.send(());
}

// ============================================================================
// C4：SQLite 持久化恢复 + 旧版 JSON 启动迁移 + 存储故障注入 500 storage_internal_error
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c4_persistence_legacy_migration_and_storage_fault_injection() {
    init_test_tracing();
    let dir = TempDirGuard::new("velox-config-e2e-c4").unwrap();
    let client = http_client();

    // 预置旧版合法 JSON 与损坏 JSON
    std::fs::write(
        dir.path().join("legacy_ns.json"),
        r#"{"k1":{"from":"v01"},"k2":123}"#,
    )
    .unwrap();
    std::fs::write(dir.path().join("broken_ns.json"), "{corrupted-json").unwrap();

    // 启动迁移并捕获内存日志断言 WARN（跳过损坏文件）与 INFO（迁移完成）
    let data_dir = dir.path().to_path_buf();
    let (store1, open_logs) =
        capture_logs_async(async move { Store::open(&data_dir, Duration::from_secs(60)).unwrap() })
            .await;
    assert!(
        open_logs
            .iter()
            .any(|l| l.contains("skip corrupted legacy file")),
        "应记录跳过损坏旧文件 WARN：{open_logs:?}"
    );
    assert!(dir.path().join("legacy_ns.json.migrated").exists());
    assert!(!dir.path().join("legacy_ns.json").exists());
    assert!(dir.path().join("broken_ns.json").exists());

    let (base1, shutdown1) = spawn_in_process_config(Arc::new(store1), 10).await;
    // 验证迁移数据可读，并写入新数据
    let migrated: Value = client
        .get(format!("{base1}/api/v1/config/legacy_ns/k1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(migrated, json!({"from": "v01"}));

    client
        .put(format!("{base1}/api/v1/config/persisted/key"))
        .json(&json!({"survives": true}))
        .send()
        .await
        .unwrap();
    let _ = shutdown1.send(());

    // 模拟重启：同 data_dir 重新打开 Store（禁用缓存确保直读 SQLite）
    let store2 = Arc::new(Store::open(dir.path(), Duration::ZERO).unwrap());
    let (base2, shutdown2) = spawn_in_process_config(Arc::clone(&store2), 10).await;
    let recovered: Value = client
        .get(format!("{base2}/api/v1/config/persisted/key"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recovered, json!({"survives": true}));

    // 故障注入：删除底层 config 表模拟存储损坏，验证 HTTP 500 storage_internal_error
    {
        let conn = rusqlite::Connection::open(dir.path().join("velox-config.db")).unwrap();
        conn.execute("DROP TABLE config", []).unwrap();
    }
    let fault_resp = client
        .get(format!("{base2}/api/v1/config/persisted/key"))
        .send()
        .await
        .unwrap();
    assert_eq!(fault_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let fault_body: Value = fault_resp.json().await.unwrap();
    assert_eq!(fault_body["code"], "storage_internal_error");

    let _ = shutdown2.send(());
}

// ============================================================================
// C5：进程生命周期黑盒补充（真实 binary + ENV 覆盖 + fail-fast + 优雅退出）
// ============================================================================

#[tokio::test]
async fn c5_subprocess_env_override_fail_fast_and_graceful_shutdown() {
    let bin = env!("CARGO_BIN_EXE_velox-config");
    let dir = TempDirGuard::new("velox-config-e2e-c5").unwrap();

    // ① 非法配置 fail-fast：max_concurrent_requests=0
    let bad_cfg = dir.path().join("bad.toml");
    std::fs::write(
        &bad_cfg,
        "[server]\naddr = \"127.0.0.1:0\"\nmax_concurrent_requests = 0\n",
    )
    .unwrap();
    let out_bad = Command::new(bin)
        .arg(&bad_cfg)
        .env_remove("VELOX_CONFIG__SERVER__MAX_CONCURRENT_REQUESTS")
        .env_remove("VELOX_CONFIG__LOG__LEVEL")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-config 失败");
    assert!(!out_bad.status.success(), "非法并发上限应启动失败");
    let stderr_bad = String::from_utf8_lossy(&out_bad.stderr);
    assert!(
        stderr_bad.contains("max_concurrent_requests"),
        "stderr 应包含字段名：{stderr_bad}"
    );

    // ② 非法日志级别 fail-fast（验证 velox-common 等级链集成）
    let out_bad_log = Command::new(bin)
        .env("VELOX_CONFIG__LOG__LEVEL", "not_a_level")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-config 失败");
    assert!(!out_bad_log.status.success(), "非法日志级别应启动失败");

    // ③ 正常启动 + VELOX_CONFIG__* 环境变量覆盖 + HTTP 验证 + SIGINT 优雅退出
    let port = pick_free_port();
    let data_dir: PathBuf = dir.path().join("data");
    let log_dir: PathBuf = dir.path().join("logs");
    let toml_path = dir.path().join("valid.toml");
    std::fs::write(
        &toml_path,
        "[server]\naddr = \"127.0.0.1:1\"\nmax_concurrent_requests = 5\n",
    )
    .unwrap();

    let mut child = ChildGuard::new(
        Command::new(bin)
            .arg(&toml_path)
            .env("VELOX_CONFIG__SERVER__ADDR", format!("127.0.0.1:{port}"))
            .env("VELOX_CONFIG__STORAGE__DATA_DIR", &data_dir)
            .env("VELOX_CONFIG__LOG__DIR", &log_dir)
            .env("VELOX_CONFIG__LOG__LEVEL", "warn")
            .env("VELOX_CONFIG__SERVER__MAX_CONCURRENT_REQUESTS", "4")
            .env_remove("RUST_LOG")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("启动 velox-config 失败"),
    );

    let client = http_client();
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < deadline {
        if let Ok(Some(st)) = child.try_wait() {
            panic!("velox-config 子进程提前退出：{st}");
        }
        if let Ok(resp) = client.get(format!("{base}/healthz")).send().await {
            if resp.status() == StatusCode::OK {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "velox-config 在超时前未通过 /healthz");

    let put_status = client
        .put(format!("{base}/api/v1/config/boot/k"))
        .json(&json!({"env_override": true}))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(put_status, StatusCode::OK);

    // 发送 SIGINT 触发 tokio::signal::ctrl_c() 优雅退出
    let exited = child
        .sigint_and_wait(Duration::from_secs(5))
        .await
        .expect("velox-config 收到 SIGINT 后未在 5s 内优雅退出");
    assert!(
        exited.success(),
        "velox-config 收到 SIGINT 应以 0 码优雅退出：{exited:?}"
    );
}

// ============================================================================
// C6：Prometheus `/metrics` + 缓存命中/未命中 + 限流饱和期豁免 + W3C traceparent（TC-4.1）
// ============================================================================

/// 从 Prometheus 文本中解析无标签指标的整数样本值（忽略 `# HELP` / `# TYPE` 注释行）。
fn parse_prom_u64(body: &str, metric: &str) -> Option<u64> {
    body.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(metric)?;
        let val_str = rest.strip_prefix(' ')?.trim();
        val_str.parse::<u64>().ok()
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c6_prometheus_metrics_cache_limit_exempt_and_traceparent() {
    init_test_tracing();
    let dir = TempDirGuard::new("velox-config-e2e-c6").unwrap();
    let store = Arc::new(Store::open(dir.path(), Duration::from_secs(60)).unwrap());
    let (base, shutdown) = spawn_in_process_config(Arc::clone(&store), 10).await;
    let client = http_client();

    // 1. 写配置 → 首读（cache miss）→ 二次读（cache hit）
    let put_resp = client
        .put(format!("{base}/api/v1/config/obs_ns/k1"))
        .json(&json!({"enabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);

    let first_read = client
        .get(format!("{base}/api/v1/config/obs_ns/k1"))
        .send()
        .await
        .unwrap();
    assert_eq!(first_read.status(), StatusCode::OK);
    assert_eq!(
        first_read.json::<Value>().await.unwrap(),
        json!({"enabled": true})
    );

    let second_read = client
        .get(format!("{base}/api/v1/config/obs_ns/k1"))
        .send()
        .await
        .unwrap();
    assert_eq!(second_read.status(), StatusCode::OK);
    assert_eq!(
        second_read.json::<Value>().await.unwrap(),
        json!({"enabled": true})
    );

    // 2. GET /metrics 断言 200 + Prometheus 0.0.4 内容类型 + 缓存与 HTTP RED 指标
    let metrics_resp = client.get(format!("{base}/metrics")).send().await.unwrap();
    assert_eq!(metrics_resp.status(), StatusCode::OK);
    let content_type = metrics_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        content_type.contains("text/plain; version=0.0.4"),
        "Content-Type 应符合 Prometheus 0.0.4：{content_type}"
    );
    let metrics_body = metrics_resp.text().await.unwrap();
    let misses = parse_prom_u64(&metrics_body, "velox_config_cache_misses_total")
        .expect("应输出 velox_config_cache_misses_total");
    let hits = parse_prom_u64(&metrics_body, "velox_config_cache_hits_total")
        .expect("应输出 velox_config_cache_hits_total");
    assert!(
        misses >= 1,
        "首读应产生 cache miss >= 1，实际：{misses}\n{metrics_body}"
    );
    assert!(
        hits >= 1,
        "二次读应产生 cache hit >= 1，实际：{hits}\n{metrics_body}"
    );
    assert!(
        metrics_body.contains("velox_config_http_requests_total"),
        "应包含 velox_config_http_requests_total：\n{metrics_body}"
    );
    assert!(
        metrics_body.contains("velox_config_http_request_duration_seconds_bucket"),
        "应包含直方图 _bucket：\n{metrics_body}"
    );

    // 3. 携带合法 traceparent + x-request-id → 回写同 trace_id 的 traceparent 与一致的 x-request-id
    let incoming_tid = "4bf92f3577b34da6a3ce929d0e0e4736";
    let incoming_span = "00f067aa0ba902b7";
    let incoming_tp = format!("00-{incoming_tid}-{incoming_span}-01");
    let traced_resp = client
        .get(format!("{base}/api/v1/config/obs_ns/k1"))
        .header(velox_common::trace::TRACEPARENT_HEADER, &incoming_tp)
        .header(velox_common::trace::REQUEST_ID_HEADER, "req-config-c6")
        .send()
        .await
        .unwrap();
    assert_eq!(traced_resp.status(), StatusCode::OK);
    let echoed_tp = traced_resp
        .headers()
        .get(velox_common::trace::TRACEPARENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("响应应回写 traceparent");
    let (out_tid, out_span, out_flags) =
        velox_common::trace::parse_traceparent(echoed_tp).expect("响应 traceparent 必须合法");
    assert_eq!(out_tid, incoming_tid, "应保留入站 trace_id");
    assert_ne!(out_span, incoming_span, "本服务应生成独立 span_id");
    assert_eq!(out_flags, 1);
    assert_eq!(
        traced_resp
            .headers()
            .get(velox_common::trace::REQUEST_ID_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("req-config-c6")
    );

    // 不带 traceparent 时自动生成合法 traceparent，且 x-request-id 回退为 trace_id
    let auto_resp = client
        .get(format!("{base}/api/v1/config/obs_ns/k1"))
        .send()
        .await
        .unwrap();
    assert_eq!(auto_resp.status(), StatusCode::OK);
    let gen_tp = auto_resp
        .headers()
        .get(velox_common::trace::TRACEPARENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("缺失入站 traceparent 时应自动生成");
    let (gen_tid, _, _) =
        velox_common::trace::parse_traceparent(gen_tp).expect("自动生成的 traceparent 必须合法");
    assert_eq!(
        auto_resp
            .headers()
            .get(velox_common::trace::REQUEST_ID_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some(gen_tid.as_str())
    );

    let _ = shutdown.send(());

    // 4. 门闩占满 max_concurrent_requests = 1：业务请求 429，同时 /metrics 豁免返回 200 且 rate_limited_total >= 1
    let (entered_tx, mut entered_rx) = mpsc::channel(4);
    let (release_tx, release_rx) = watch::channel(false);
    let latch = SlowLatch {
        entered_tx,
        release_rx,
    };
    let limit = ConcurrencyLimit::new(1);
    let limited_routes = limit_routes(
        limit.clone(),
        Router::new().route("/api/v1/config/slow/k", get(held_business_route)),
    );
    let sat_app = api::with_observability(limited_routes, &store, limit).with_state(latch);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sat_addr = listener.local_addr().unwrap();
    let (sat_shutdown_tx, sat_shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, sat_app)
            .with_graceful_shutdown(async move {
                let _ = sat_shutdown_rx.await;
            })
            .await;
    });
    let sat_base = format!("http://{sat_addr}");
    let slow_url = format!("{sat_base}/api/v1/config/slow/k");

    // 占满唯一并发名额
    let c_hold = client.clone();
    let u_hold = slow_url.clone();
    let hold_task = tokio::spawn(async move { c_hold.get(u_hold).send().await.unwrap().status() });
    entered_rx.recv().await.unwrap();

    // 业务请求触发 429
    let rej_resp = client.get(&slow_url).send().await.unwrap();
    assert_eq!(rej_resp.status(), StatusCode::TOO_MANY_REQUESTS);

    // 饱和期间 /metrics 豁免仍返回 200，且 velox_config_rate_limited_total >= 1
    let sat_metrics = client
        .get(format!("{sat_base}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        sat_metrics.status(),
        StatusCode::OK,
        "并发限流饱和期间 /metrics 必须豁免并返回 200"
    );
    let sat_ct = sat_metrics
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        sat_ct.contains("text/plain; version=0.0.4"),
        "饱和期间 /metrics Content-Type 异常：{sat_ct}"
    );
    let sat_body = sat_metrics.text().await.unwrap();
    let rate_limited = parse_prom_u64(&sat_body, "velox_config_rate_limited_total")
        .expect("应输出 velox_config_rate_limited_total");
    assert!(
        rate_limited >= 1,
        "触发 429 后 velox_config_rate_limited_total 应 >= 1，实际：{rate_limited}\n{sat_body}"
    );

    let _ = release_tx.send(true);
    assert_eq!(hold_task.await.unwrap(), StatusCode::OK);
    let _ = sat_shutdown_tx.send(());
}

// ============================================================================
// C7：Watch 四分支 + Namespace 过滤 + 活跃连接指标 + 并发限流隔离（TC-2.1）
// ============================================================================

fn http_client_with_timeout(timeout: Duration) -> Client {
    Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
        .expect("构建 reqwest 客户端失败")
}

async fn wait_watch_active_gauge(client: &Client, base: &str, expected: u64) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(resp) = client.get(format!("{base}/metrics")).send().await {
            if resp.status() == StatusCode::OK {
                if let Ok(body) = resp.text().await {
                    if parse_prom_u64(&body, "velox_config_watch_active_connections")
                        == Some(expected)
                    {
                        return;
                    }
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "等待 velox_config_watch_active_connections == {expected} 超时"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c7_config_watch_four_branches_namespace_filter_and_limit_isolation() {
    init_test_tracing();
    let dir = TempDirGuard::new("velox-config-e2e-c7").unwrap();
    let store = Arc::new(Store::open(dir.path(), Duration::from_secs(60)).unwrap());
    let (base, shutdown) = spawn_in_process_config(Arc::clone(&store), 10).await;
    let client = http_client();
    let long_client = http_client_with_timeout(Duration::from_secs(15));

    // 1. 缺省 revision 立即返回 200（全量与单命名空间）
    let t0 = Instant::now();
    let init_all = client
        .get(format!("{base}/api/v1/config/watch"))
        .send()
        .await
        .unwrap();
    assert_eq!(init_all.status(), StatusCode::OK);
    assert!(t0.elapsed() < Duration::from_millis(500));
    let init_all_body: Value = init_all.json().await.unwrap();
    assert_eq!(init_all_body["revision"], 0);
    assert_eq!(init_all_body["namespaces"], json!({}));

    let init_ns = client
        .get(format!("{base}/api/v1/config/watch?namespace=app-a"))
        .send()
        .await
        .unwrap();
    assert_eq!(init_ns.status(), StatusCode::OK);
    let init_ns_body: Value = init_ns.json().await.unwrap();
    assert_eq!(init_ns_body["revision"], 0);
    assert_eq!(init_ns_body["namespace"], "app-a");
    assert_eq!(init_ns_body["items"], json!({}));

    // 2. 非法参数返回 400
    for uri in [
        "/api/v1/config/watch?timeout_secs=0",
        "/api/v1/config/watch?timeout_secs=301",
        "/api/v1/config/watch?revision=abc",
    ] {
        let resp = client.get(format!("{base}{uri}")).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{uri}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["code"], "invalid_parameter", "{uri}");
    }
    let bad_ns = client
        .get(format!("{base}/api/v1/config/watch?namespace=bad$ns"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ns.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_ns.json::<Value>().await.unwrap()["code"],
        "invalid_namespace"
    );

    // 3. 挂起订阅 app-a：验证活跃连接指标、无关命名空间不误唤醒、目标命名空间 500ms 内唤醒
    let cur_rev = init_ns_body["revision"].as_u64().unwrap();
    let watch_url =
        format!("{base}/api/v1/config/watch?namespace=app-a&revision={cur_rev}&timeout_secs=10");
    let watch_client = long_client.clone();
    let watch_task = tokio::spawn(async move {
        let resp = watch_client.get(watch_url).send().await.unwrap();
        let status = resp.status();
        let body: Value = resp.json().await.unwrap();
        (status, body)
    });

    wait_watch_active_gauge(&client, &base, 1).await;

    // 写入无关命名空间 app-b/k1：150ms 内不得误唤醒
    let put_b = client
        .put(format!("{base}/api/v1/config/app-b/k1"))
        .json(&json!("other"))
        .send()
        .await
        .unwrap();
    assert_eq!(put_b.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !watch_task.is_finished(),
        "写入无关命名空间 app-b 不得误唤醒订阅 app-a 的 watch"
    );
    wait_watch_active_gauge(&client, &base, 1).await;

    // 写入目标命名空间 app-a/k1：500ms 内立刻唤醒
    let t_wake = Instant::now();
    let put_a = client
        .put(format!("{base}/api/v1/config/app-a/k1"))
        .json(&json!({"v": 42}))
        .send()
        .await
        .unwrap();
    assert_eq!(put_a.status(), StatusCode::OK);

    let (w_status, w_body) = tokio::time::timeout(Duration::from_millis(500), watch_task)
        .await
        .expect("写入目标命名空间后应在 500ms 内唤醒 watch")
        .unwrap();
    assert_eq!(w_status, StatusCode::OK);
    assert!(t_wake.elapsed() < Duration::from_millis(500));
    assert_eq!(w_body["namespace"], "app-a");
    let latest_rev = w_body["revision"].as_u64().unwrap();
    assert!(
        latest_rev > cur_rev,
        "唤醒后的 revision 应推进：cur={cur_rev}, latest={latest_rev}"
    );
    assert_eq!(w_body["items"]["k1"], json!({"v": 42}));

    // 唤醒后活跃连接指标归 0
    wait_watch_active_gauge(&client, &base, 0).await;

    // 4. 过旧与过大 revision 立即返回并纠正游标
    let stale_t = Instant::now();
    let stale = client
        .get(format!(
            "{base}/api/v1/config/watch?revision=0&timeout_secs=10"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::OK);
    assert!(stale_t.elapsed() < Duration::from_millis(500));
    let stale_body: Value = stale.json().await.unwrap();
    assert_eq!(stale_body["revision"], latest_rev);
    assert_eq!(stale_body["namespaces"]["app-a"]["k1"], json!({"v": 42}));

    let future_t = Instant::now();
    let future = client
        .get(format!(
            "{base}/api/v1/config/watch?revision=99999&timeout_secs=10"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(future.status(), StatusCode::OK);
    assert!(future_t.elapsed() < Duration::from_millis(500));
    let future_body: Value = future.json().await.unwrap();
    assert_eq!(future_body["revision"], latest_rev);

    // 5. 超时空转返回 200
    let timeout_t = Instant::now();
    let timed_out = long_client
        .get(format!(
            "{base}/api/v1/config/watch?namespace=app-a&revision={latest_rev}&timeout_secs=1"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(timed_out.status(), StatusCode::OK);
    assert!(
        timeout_t.elapsed() >= Duration::from_millis(800),
        "挂起超时不应过早返回：{:?}",
        timeout_t.elapsed()
    );
    let timed_out_body: Value = timed_out.json().await.unwrap();
    assert_eq!(timed_out_body["revision"], latest_rev);
    assert_eq!(timed_out_body["items"]["k1"], json!({"v": 42}));

    let _ = shutdown.send(());

    // 6. 并发限流隔离：max_concurrent_requests = 1 + 阻塞门闩占满业务池返回 429，
    //    同时保持挂起 watch 不占业务名额且在饱和期仍能正常唤醒
    let iso_dir = TempDirGuard::new("velox-config-e2e-c7-iso").unwrap();
    let iso_store = Arc::new(Store::open(iso_dir.path(), Duration::from_secs(60)).unwrap());
    let (entered_tx, mut entered_rx) = mpsc::channel(4);
    let (release_tx, release_rx) = watch::channel(false);
    let latch = SlowLatch {
        entered_tx,
        release_rx,
    };
    let limit = ConcurrencyLimit::new(1);
    let slow_route = limit_routes(
        limit.clone(),
        Router::new()
            .route("/test/slow", get(held_business_route))
            .with_state(latch),
    );
    let (iso_watch_shutdown_tx, iso_watch_shutdown_rx) = watch::channel(false);
    let iso_app =
        api::router_with_limit_and_shutdown(Arc::clone(&iso_store), limit, iso_watch_shutdown_rx)
            .merge(slow_route);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let iso_addr = listener.local_addr().unwrap();
    let (iso_srv_shutdown_tx, iso_srv_shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, iso_app)
            .with_graceful_shutdown(async move {
                let _ = iso_srv_shutdown_rx.await;
            })
            .await;
    });
    let iso_base = format!("http://{iso_addr}");

    // 先挂起一个 watch（不得占用业务并发限流池的唯一名额）
    let iso_watch_client = long_client.clone();
    let iso_watch_url =
        format!("{iso_base}/api/v1/config/watch?namespace=iso&revision=0&timeout_secs=10");
    let iso_watch_task = tokio::spawn(async move {
        let resp = iso_watch_client.get(iso_watch_url).send().await.unwrap();
        let status = resp.status();
        let body: Value = resp.json().await.unwrap();
        (status, body)
    });
    wait_watch_active_gauge(&client, &iso_base, 1).await;

    // 占满唯一的业务并发名额（若 watch 占了名额，这里将直接 429 而不会进入门闩）
    let hold_client = long_client.clone();
    let slow_url = format!("{iso_base}/test/slow");
    let hold_task =
        tokio::spawn(async move { hold_client.get(slow_url).send().await.unwrap().status() });
    tokio::time::timeout(Duration::from_secs(2), entered_rx.recv())
        .await
        .expect("挂起 watch 不得占用业务并发名额")
        .unwrap();

    // 业务池已饱和，普通业务请求返回 429
    let rejected = client
        .get(format!("{iso_base}/api/v1/config"))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        rejected.json::<Value>().await.unwrap()["code"],
        "too_many_requests"
    );

    // 业务池 429 饱和期间：/metrics 豁免返回 200，且触发变更可正常唤醒挂起 watch
    let metrics_resp = client
        .get(format!("{iso_base}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(metrics_resp.status(), StatusCode::OK);
    let metrics_text = metrics_resp.text().await.unwrap();
    assert_eq!(
        parse_prom_u64(&metrics_text, "velox_config_watch_active_connections"),
        Some(1)
    );
    assert!(parse_prom_u64(&metrics_text, "velox_config_rate_limited_total").unwrap_or(0) >= 1);

    iso_store.put("iso", "k1", json!("woke")).await.unwrap();
    let (iso_w_status, iso_w_body) =
        tokio::time::timeout(Duration::from_millis(500), iso_watch_task)
            .await
            .expect("业务池饱和期间挂起 watch 仍应在 500ms 内正常唤醒")
            .unwrap();
    assert_eq!(iso_w_status, StatusCode::OK);
    assert_eq!(iso_w_body["items"]["k1"], json!("woke"));
    wait_watch_active_gauge(&client, &iso_base, 0).await;

    // 释放门闩，业务恢复 200
    let _ = release_tx.send(true);
    assert_eq!(hold_task.await.unwrap(), StatusCode::OK);
    let recovered = client
        .get(format!("{iso_base}/api/v1/config"))
        .send()
        .await
        .unwrap();
    assert_eq!(recovered.status(), StatusCode::OK);

    let _ = iso_watch_shutdown_tx.send(true);
    let _ = iso_srv_shutdown_tx.send(());
}

// ============================================================================
// C8：版本历史 + 一键回滚 + 重启持久化 + 挂起 Watch 优雅关停（TC-3.1）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c8_config_history_rollback_persistence_and_watch_graceful_shutdown() {
    init_test_tracing();
    let dir = TempDirGuard::new("velox-config-e2e-c8").unwrap();
    let store = Arc::new(Store::open(dir.path(), Duration::from_secs(60)).unwrap());
    let (base, shutdown) = spawn_in_process_config(Arc::clone(&store), 10).await;
    let client = http_client();
    let long_client = http_client_with_timeout(Duration::from_secs(35));

    // 1. 连续 PUT v1 → PUT v2 → DELETE
    assert_eq!(
        client
            .put(format!("{base}/api/v1/config/hist_ns/k1"))
            .json(&json!("v1"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        client
            .put(format!("{base}/api/v1/config/hist_ns/k1"))
            .json(&json!("v2"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        client
            .delete(format!("{base}/api/v1/config/hist_ns/k1"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // 2. 查询 history 断言 3 条倒序记录及 limit=2、非法 limit 返回 400
    let hist_resp = client
        .get(format!("{base}/api/v1/config/hist_ns/k1/history?limit=10"))
        .send()
        .await
        .unwrap();
    assert_eq!(hist_resp.status(), StatusCode::OK);
    let hist_body: Value = hist_resp.json().await.unwrap();
    assert_eq!(hist_body["namespace"], "hist_ns");
    assert_eq!(hist_body["key"], "k1");
    let entries = hist_body["history"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["action"], "delete");
    assert!(entries[0]["value"].is_null());
    assert_eq!(entries[1]["action"], "put");
    assert_eq!(entries[1]["value"], json!("v2"));
    assert_eq!(entries[2]["action"], "put");
    assert_eq!(entries[2]["value"], json!("v1"));

    let rev_del = entries[0]["revision"].as_u64().unwrap();
    let rev_v2 = entries[1]["revision"].as_u64().unwrap();
    let rev_v1 = entries[2]["revision"].as_u64().unwrap();
    assert!(rev_del > rev_v2 && rev_v2 > rev_v1);

    let limited_resp = client
        .get(format!("{base}/api/v1/config/hist_ns/k1/history?limit=2"))
        .send()
        .await
        .unwrap();
    assert_eq!(limited_resp.status(), StatusCode::OK);
    let limited_entries = limited_resp.json::<Value>().await.unwrap()["history"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(limited_entries.len(), 2);
    assert_eq!(limited_entries[0]["action"], "delete");
    assert_eq!(limited_entries[1]["action"], "put");

    for bad_limit in ["0", "201", "abc"] {
        let resp = client
            .get(format!(
                "{base}/api/v1/config/hist_ns/k1/history?limit={bad_limit}"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "limit={bad_limit}");
        assert_eq!(
            resp.json::<Value>().await.unwrap()["code"],
            "invalid_parameter"
        );
    }

    // 3. 挂起 watch，再调用 POST .../rollback 回滚至 v1，验证恢复旧值、新增历史、并唤醒 watch
    let watch_client = long_client.clone();
    let watch_url =
        format!("{base}/api/v1/config/watch?namespace=hist_ns&revision={rev_del}&timeout_secs=10");
    let watch_task = tokio::spawn(async move {
        let resp = watch_client.get(watch_url).send().await.unwrap();
        let status = resp.status();
        let body: Value = resp.json().await.unwrap();
        (status, body)
    });
    wait_watch_active_gauge(&client, &base, 1).await;

    let rb_resp = client
        .post(format!("{base}/api/v1/config/hist_ns/k1/rollback"))
        .json(&json!({ "revision": rev_v1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(rb_resp.status(), StatusCode::OK);
    let rb_body: Value = rb_resp.json().await.unwrap();
    assert_eq!(rb_body["ok"], true);
    assert_eq!(rb_body["rolled_back_to"], rev_v1);
    let rev_rb = rb_body["revision"].as_u64().unwrap();
    assert!(rev_rb > rev_del);

    // 挂起 watch 应在 500ms 内被回滚事件唤醒
    let (w_status, w_body) = tokio::time::timeout(Duration::from_millis(500), watch_task)
        .await
        .expect("rollback 应在 500ms 内唤醒挂起 watch")
        .unwrap();
    assert_eq!(w_status, StatusCode::OK);
    assert_eq!(w_body["revision"], rev_rb);
    assert_eq!(w_body["items"]["k1"], json!("v1"));

    // GET 读回 v1，history 增至 4 条且最新为 rollback
    let got_v1: Value = client
        .get(format!("{base}/api/v1/config/hist_ns/k1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got_v1, json!("v1"));

    let hist4_body: Value = client
        .get(format!("{base}/api/v1/config/hist_ns/k1/history?limit=10"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries4 = hist4_body["history"].as_array().unwrap();
    assert_eq!(entries4.len(), 4);
    assert_eq!(entries4[0]["action"], "rollback");
    assert_eq!(entries4[0]["revision"], rev_rb);
    assert_eq!(entries4[0]["value"], json!("v1"));

    // 4. 回滚不存在 revision 返回 404 revision_not_found
    let not_found_rb = client
        .post(format!("{base}/api/v1/config/hist_ns/k1/rollback"))
        .json(&json!({ "revision": 999_999 }))
        .send()
        .await
        .unwrap();
    assert_eq!(not_found_rb.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        not_found_rb.json::<Value>().await.unwrap()["code"],
        "revision_not_found"
    );

    let _ = shutdown.send(());

    // 5. 重启打开同一 SQLite 验证历史不丢失且 revision 续增不断档
    let store2 = Arc::new(Store::open(dir.path(), Duration::ZERO).unwrap());
    let (base2, shutdown2) = spawn_in_process_config(Arc::clone(&store2), 10).await;
    let persisted_hist: Value = client
        .get(format!("{base2}/api/v1/config/hist_ns/k1/history?limit=10"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(persisted_hist["history"].as_array().unwrap().len(), 4);

    assert_eq!(
        client
            .put(format!("{base2}/api/v1/config/hist_ns/k1"))
            .json(&json!("v3"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let after_restart: Value = client
        .get(format!("{base2}/api/v1/config/hist_ns/k1/history?limit=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rev_v3 = after_restart["history"][0]["revision"].as_u64().unwrap();
    assert!(
        rev_v3 > rev_rb,
        "重启后 revision 必须单调续增：before={rev_rb}, after={rev_v3}"
    );
    let _ = shutdown2.send(());

    // 6. 真实 velox-config binary 子进程：存在挂起 watch（timeout_secs=30）时发送 SIGINT，
    //    3s 内退出码 0 干净结束（不阻塞 30s）
    let bin = env!("CARGO_BIN_EXE_velox-config");
    let sub_dir = TempDirGuard::new("velox-config-e2e-c8-sub").unwrap();
    let port = pick_free_port();
    let data_dir: PathBuf = sub_dir.path().join("data");
    let log_dir: PathBuf = sub_dir.path().join("logs");

    let mut child = ChildGuard::new(
        Command::new(bin)
            .env("VELOX_CONFIG__SERVER__ADDR", format!("127.0.0.1:{port}"))
            .env("VELOX_CONFIG__STORAGE__DATA_DIR", &data_dir)
            .env("VELOX_CONFIG__LOG__DIR", &log_dir)
            .env("VELOX_CONFIG__LOG__LEVEL", "warn")
            .env_remove("RUST_LOG")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("启动 velox-config 子进程失败"),
    );

    let sub_base = format!("http://127.0.0.1:{port}");
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < ready_deadline {
        if let Ok(Some(st)) = child.try_wait() {
            panic!("velox-config 子进程提前退出：{st}");
        }
        if let Ok(resp) = client.get(format!("{sub_base}/healthz")).send().await {
            if resp.status() == StatusCode::OK {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "velox-config 子进程在超时前未通过 /healthz");

    let sub_watch_client = long_client.clone();
    let sub_watch_url = format!("{sub_base}/api/v1/config/watch?revision=0&timeout_secs=30");
    let sub_watch_task =
        tokio::spawn(async move { sub_watch_client.get(sub_watch_url).send().await });
    wait_watch_active_gauge(&client, &sub_base, 1).await;

    let t_sig = Instant::now();
    let exited = child
        .sigint_and_wait(Duration::from_secs(3))
        .await
        .expect("存在挂起 watch 时 velox-config 收到 SIGINT 必须在 3s 内优雅退出");
    assert!(
        exited.success(),
        "velox-config 收到 SIGINT 应以 0 码优雅退出：{exited:?}"
    );
    assert!(
        t_sig.elapsed() < Duration::from_secs(3),
        "优雅退出耗时不应阻塞 30s：{:?}",
        t_sig.elapsed()
    );

    let sub_watch_res = tokio::time::timeout(Duration::from_secs(2), sub_watch_task)
        .await
        .expect("子进程关停后挂起 watch 应迅速返回")
        .unwrap();
    if let Ok(resp) = sub_watch_res {
        assert_eq!(resp.status(), StatusCode::OK);
    }
}

// ============================================================================
// C9：API Token 鉴权（WriteOnly / protect_reads / 多 Token 轮换 / fail-fast，TC-4.1）
// ============================================================================

async fn spawn_in_process_config_with_auth(
    store: Arc<Store>,
    max_concurrent: usize,
    auth: velox_common::AuthGuard,
) -> (String, watch::Sender<bool>, oneshot::Sender<()>) {
    let (watch_shutdown_tx, watch_shutdown_rx) = watch::channel(false);
    let app = api::router_with_shutdown_and_auth(store, max_concurrent, watch_shutdown_rx, auth);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0 失败");
    let addr = listener.local_addr().expect("读取 local_addr 失败");
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    (format!("http://{addr}"), watch_shutdown_tx, tx)
}

async fn assert_unauthorized(resp: reqwest::Response, label: &str) {
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "{label} 应返回 401"
    );
    assert_eq!(
        resp.headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok()),
        Some("Bearer"),
        "{label} 应返回 WWW-Authenticate: Bearer"
    );
    assert!(
        resp.headers()
            .get(velox_common::trace::TRACEPARENT_HEADER)
            .is_some(),
        "{label} 401 响应应回写 traceparent"
    );
    assert!(
        resp.headers()
            .get(velox_common::trace::REQUEST_ID_HEADER)
            .is_some(),
        "{label} 401 响应应回写 x-request-id"
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body["code"], "unauthorized",
        "{label} 错误码应为 unauthorized：{body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c9_api_token_auth_write_only_protect_reads_and_fail_fast() {
    init_test_tracing();
    let client = http_client();

    // 模式 A：WriteOnly（tokens = ["cfg-old", "cfg-new"], protect_reads = false）
    let dir_a = TempDirGuard::new("velox-config-e2e-c9-a").unwrap();
    let store_a = Arc::new(Store::open(dir_a.path(), Duration::from_secs(60)).unwrap());
    let auth_a = velox_common::AuthGuard::from_config(
        &velox_common::AuthConfig {
            enabled: true,
            tokens: vec!["cfg-old".to_string(), "cfg-new".to_string()],
            protect_reads: false,
        },
        velox_common::AuthScope::WriteOnly,
    );
    let (base_a, watch_tx_a, srv_tx_a) =
        spawn_in_process_config_with_auth(Arc::clone(&store_a), 10, auth_a).await;

    // 1. 写接口无 Token / 错 Token 均返回 401 unauthorized + WWW-Authenticate: Bearer
    for (label, resp) in [
        (
            "PUT 无 Token",
            client
                .put(format!("{base_a}/api/v1/config/ns/k"))
                .json(&json!("v0"))
                .send()
                .await
                .unwrap(),
        ),
        (
            "PUT 错 Token (Bearer)",
            client
                .put(format!("{base_a}/api/v1/config/ns/k"))
                .header("authorization", "Bearer wrong-token")
                .json(&json!("v0"))
                .send()
                .await
                .unwrap(),
        ),
        (
            "DELETE 无 Token",
            client
                .delete(format!("{base_a}/api/v1/config/ns/k"))
                .send()
                .await
                .unwrap(),
        ),
        (
            "DELETE 错 Token (X-Velox-Token)",
            client
                .delete(format!("{base_a}/api/v1/config/ns/k"))
                .header(velox_common::auth::VELOX_TOKEN_HEADER, "wrong-token")
                .send()
                .await
                .unwrap(),
        ),
        (
            "POST rollback 无 Token",
            client
                .post(format!("{base_a}/api/v1/config/ns/k/rollback"))
                .json(&json!({ "revision": 1 }))
                .send()
                .await
                .unwrap(),
        ),
        (
            "POST rollback 错 Token",
            client
                .post(format!("{base_a}/api/v1/config/ns/k/rollback"))
                .header("authorization", "Bearer nope")
                .json(&json!({ "revision": 1 }))
                .send()
                .await
                .unwrap(),
        ),
    ] {
        assert_unauthorized(resp, label).await;
    }

    // 2. 只读接口与 /metrics、/healthz 无需 Token 均返回 200
    for path in [
        "/api/v1/config",
        "/api/v1/config/watch",
        "/metrics",
        "/healthz",
    ] {
        let resp = client.get(format!("{base_a}{path}")).send().await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "WriteOnly 模式下 {path} 无需 Token 应返回 200"
        );
    }

    // 3. Bearer cfg-old 写入、X-Velox-Token: cfg-new 更新/回滚/删除均返回 200
    let put_old = client
        .put(format!("{base_a}/api/v1/config/ns/k"))
        .header("authorization", "Bearer cfg-old")
        .json(&json!("v1"))
        .send()
        .await
        .unwrap();
    assert_eq!(put_old.status(), StatusCode::OK);

    let hist_v1: Value = client
        .get(format!("{base_a}/api/v1/config/ns/k/history?limit=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rev_v1 = hist_v1["history"][0]["revision"].as_u64().unwrap();

    let put_new = client
        .put(format!("{base_a}/api/v1/config/ns/k"))
        .header(velox_common::auth::VELOX_TOKEN_HEADER, "cfg-new")
        .json(&json!("v2"))
        .send()
        .await
        .unwrap();
    assert_eq!(put_new.status(), StatusCode::OK);

    let rb_new = client
        .post(format!("{base_a}/api/v1/config/ns/k/rollback"))
        .header(velox_common::auth::VELOX_TOKEN_HEADER, "cfg-new")
        .json(&json!({ "revision": rev_v1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(rb_new.status(), StatusCode::OK);
    assert_eq!(
        client
            .get(format!("{base_a}/api/v1/config/ns/k"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!("v1")
    );

    let del_new = client
        .delete(format!("{base_a}/api/v1/config/ns/k"))
        .header(velox_common::auth::VELOX_TOKEN_HEADER, "cfg-new")
        .send()
        .await
        .unwrap();
    assert_eq!(del_new.status(), StatusCode::OK);

    // 验证未授权 401 记入 HTTP RED 4xx 指标且不污染并发限流 429 计数
    let metrics_a = client
        .get(format!("{base_a}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        parse_prom_u64(&metrics_a, "velox_config_rate_limited_total"),
        Some(0),
        "未授权请求不得污染 429 计数：\n{metrics_a}"
    );
    assert!(
        metrics_a.contains("status_class=\"4xx\""),
        "401 应记入 HTTP RED 4xx 指标：\n{metrics_a}"
    );

    let _ = watch_tx_a.send(true);
    let _ = srv_tx_a.send(());

    // 模式 B：protect_reads = true（保护除 /healthz 外的全部只读与 /metrics）
    let dir_b = TempDirGuard::new("velox-config-e2e-c9-b").unwrap();
    let store_b = Arc::new(Store::open(dir_b.path(), Duration::from_secs(60)).unwrap());
    let auth_b = velox_common::AuthGuard::from_config(
        &velox_common::AuthConfig {
            enabled: true,
            tokens: vec!["cfg-old".to_string(), "cfg-new".to_string()],
            protect_reads: true,
        },
        velox_common::AuthScope::WriteOnly,
    );
    let (base_b, watch_tx_b, srv_tx_b) =
        spawn_in_process_config_with_auth(Arc::clone(&store_b), 10, auth_b).await;

    assert_unauthorized(
        client
            .get(format!("{base_b}/api/v1/config"))
            .send()
            .await
            .unwrap(),
        "protect_reads GET /api/v1/config 无 Token",
    )
    .await;
    assert_unauthorized(
        client
            .get(format!("{base_b}/metrics"))
            .send()
            .await
            .unwrap(),
        "protect_reads GET /metrics 无 Token",
    )
    .await;

    let ok_cfg = client
        .get(format!("{base_b}/api/v1/config"))
        .header("authorization", "Bearer cfg-old")
        .send()
        .await
        .unwrap();
    assert_eq!(ok_cfg.status(), StatusCode::OK);

    let ok_metrics = client
        .get(format!("{base_b}/metrics"))
        .header(velox_common::auth::VELOX_TOKEN_HEADER, "cfg-new")
        .send()
        .await
        .unwrap();
    assert_eq!(ok_metrics.status(), StatusCode::OK);

    // /healthz 始终豁免鉴权
    let ok_health = client
        .get(format!("{base_b}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_health.status(), StatusCode::OK);

    let _ = watch_tx_b.send(true);
    let _ = srv_tx_b.send(());

    // 子进程 fail-fast：VELOX_CONFIG__AUTH__ENABLED=true 且无 tokens 时非零退出
    let bin = env!("CARGO_BIN_EXE_velox-config");
    let out_fail = Command::new(bin)
        .env("VELOX_CONFIG__AUTH__ENABLED", "true")
        .env_remove("VELOX_CONFIG__AUTH__TOKENS")
        .env_remove("VELOX_CONFIG__AUTH__PROTECT_READS")
        .env_remove("VELOX_CONFIG__LOG__LEVEL")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-config 失败");
    assert!(
        !out_fail.status.success(),
        "auth.enabled=true 且无 tokens 时应 fail-fast 非零退出"
    );
    let stderr = String::from_utf8_lossy(&out_fail.stderr);
    assert!(
        stderr.contains("auth.tokens"),
        "stderr 应包含可读错误原因：{stderr}"
    );
}
