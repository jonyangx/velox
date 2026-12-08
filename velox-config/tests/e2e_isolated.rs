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
