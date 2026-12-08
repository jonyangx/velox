//! velox-mesh 动态治理策略 Watch 同步隔离 E2E 套件（008-mesh-dynamic-policy）。
//!
//! 全部本地回环 `127.0.0.1:0` + `.no_proxy()`，覆盖 AC-1 ~ AC-4：
//! - `tc2_1_disabled_zero_traffic_and_enabled_live_hot_reload`：
//!   默认关闭零请求零回归；开启后毫秒热更新限流策略与指标导出；
//! - `tc2_2_invalid_remote_policy_rejected_and_delete_falls_back_to_local`：
//!   坏配置防火墙（拒绝非法阈值、计数递增、旧策略保留）与删除键回退本地基线；
//! - `tc2_3_config_center_outage_degrade_recovery_and_graceful_shutdown`：
//!   配置中心 503 降级只读保护、故障恢复自动重连生效新策略以及 `shutdown` 立即优雅退出。

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use velox_common::test_support::init_test_tracing;
use velox_common::test_support::mocks::{
    MockConfigServer, MockInstance, MockRegistryServer, MockUpstreamServer,
};
use velox_mesh::api;
use velox_mesh::config::{
    ConfigCenterConfig, LoadBalancerStrategy, PluginsConfig, ProtectionConfig,
};
use velox_mesh::discovery::Discovery;
use velox_mesh::policy_sync::{self, PolicySyncTracker};
use velox_mesh::protection::{MockClock, ProtectionManager};
use velox_mesh::{serve, MeshRuntime, MeshState};

struct InProcessDynamicMesh {
    inbound_url: String,
    admin_url: String,
    shutdown_tx: watch::Sender<bool>,
    watcher_handle: Option<JoinHandle<()>>,
}

impl Drop for InProcessDynamicMesh {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

fn http_client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
        .expect("构建测试 reqwest 客户端失败")
}

async fn spawn_mesh_with_config_center(
    registry_endpoint: &str,
    protection: Arc<ProtectionManager>,
    cfg_center: ConfigCenterConfig,
) -> InProcessDynamicMesh {
    let control_http = Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .build()
        .expect("构建控制面 reqwest 客户端失败");
    let proxy_http = Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
        .expect("构建数据面 reqwest 客户端失败");

    let discovery = Arc::new(Discovery::new(registry_endpoint.to_string(), control_http));
    let _ = discovery.refresh().await;

    let state = Arc::new(MeshState {
        discovery: Arc::clone(&discovery),
        http: proxy_http,
        started_at: Instant::now(),
    });

    let policy_sync = if cfg_center.enabled {
        PolicySyncTracker::enabled_initial()
    } else {
        PolicySyncTracker::disabled()
    };

    let rt = MeshRuntime::assemble_full(
        state,
        &PluginsConfig::default(),
        Arc::clone(&protection),
        Arc::clone(&policy_sync),
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .expect("MeshRuntime::assemble_full 失败");

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    rt.plugins.attach_shutdown(shutdown_rx.clone());

    let watcher_handle = if cfg_center.enabled {
        let config_watch_http = Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(cfg_center.watch_timeout_secs + 5))
            .no_proxy()
            .build()
            .expect("构建 config watch reqwest 客户端失败");
        Some(tokio::spawn(policy_sync::run_config_watcher(
            cfg_center,
            config_watch_http,
            protection,
            policy_sync,
            shutdown_rx.clone(),
        )))
    } else {
        None
    };

    let inbound_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定数据面随机端口失败");
    let inbound_addr = inbound_listener.local_addr().unwrap();
    let admin_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定管理面随机端口失败");
    let admin_addr = admin_listener.local_addr().unwrap();

    {
        let rt_in = Arc::clone(&rt);
        let sd_in = shutdown_rx.clone();
        tokio::spawn(async move {
            serve::serve_inbound(inbound_listener, rt_in, sd_in).await;
        });
    }
    {
        let admin_app = api::admin_router(rt);
        let mut sd_ad = shutdown_rx;
        tokio::spawn(async move {
            let _ = axum::serve(admin_listener, admin_app)
                .with_graceful_shutdown(async move {
                    let _ = sd_ad.changed().await;
                })
                .await;
        });
    }

    InProcessDynamicMesh {
        inbound_url: format!("http://{inbound_addr}"),
        admin_url: format!("http://{admin_addr}"),
        shutdown_tx,
        watcher_handle,
    }
}

async fn get_json(client: &Client, url: &str) -> Value {
    let resp = client
        .get(url)
        .send()
        .await
        .unwrap_or_else(|e| panic!("GET {url} 失败：{e}"));
    assert_eq!(resp.status(), StatusCode::OK, "GET {url} 应返回 200");
    resp.json::<Value>()
        .await
        .unwrap_or_else(|e| panic!("解析 {url} JSON 失败：{e}"))
}

async fn get_text(client: &Client, url: &str) -> String {
    let resp = client
        .get(url)
        .send()
        .await
        .unwrap_or_else(|e| panic!("GET {url} 失败：{e}"));
    assert_eq!(resp.status(), StatusCode::OK, "GET {url} 应返回 200");
    resp.text()
        .await
        .unwrap_or_else(|e| panic!("读取 {url} 文本失败：{e}"))
}

fn assert_metric_line(metrics_text: &str, expected: &str) {
    assert!(
        metrics_text.lines().any(|line| line.trim() == expected),
        "Prometheus /metrics 应包含指标行 `{expected}`，实际输出：\n{metrics_text}"
    );
}

async fn wait_until<F, Fut>(timeout: Duration, desc: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if cond().await {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "等待条件超时（{}ms）：{desc}",
            timeout.as_millis()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn rate_limit_policy_qps1_burst1(service: &str) -> Value {
    json!({
        "protection": {
            "services": {
                service: {
                    "rate_limit": {
                        "enabled": true,
                        "qps": 1,
                        "burst": 1,
                        "max_concurrent": 0
                    }
                }
            }
        }
    })
}

/// TC-2.1（AC-1 / AC-2）：
/// - 默认关闭时 `config_sync_state="disabled"`、`policy_source="local"` 且向 MockConfigServer 发出 0 请求；
/// - 开启后写入限流 `qps=1, burst=1`，500ms 内生效，第 1 次 200、第 2 次 429 `rate_limited`，
///   管理面 `/protection` 与 `/metrics` 如实反映 `config_center` 与 `velox_mesh_config_sync_state 1`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc2_1_disabled_zero_traffic_and_enabled_live_hot_reload() {
    init_test_tracing();

    let registry = MockRegistryServer::start().await;
    let mock_cfg = MockConfigServer::start().await;
    let upstream = MockUpstreamServer::start("dp-up").await;
    registry.control().set_service_instances(
        "policy-svc",
        vec![MockInstance::healthy(
            "policy-svc",
            upstream.address(),
            upstream.port(),
        )],
    );

    let client = http_client();

    // 1. 默认关闭形态：零请求、disabled、local
    {
        let clock = Arc::new(MockClock::new());
        let protection = Arc::new(ProtectionManager::with_clock(
            ProtectionConfig::default(),
            LoadBalancerStrategy::RoundRobin,
            clock,
        ));
        let disabled_cfg = ConfigCenterConfig {
            enabled: false,
            endpoint: mock_cfg.base_url().to_string(),
            namespace: "velox-mesh".to_string(),
            policy_key: "governance".to_string(),
            watch_timeout_secs: 5,
            watch_backoff_base_ms: 50,
            watch_backoff_max_ms: 200,
            auth_token: String::new(),
        };
        let mesh =
            spawn_mesh_with_config_center(registry.base_url(), protection, disabled_cfg).await;

        tokio::time::sleep(Duration::from_millis(80)).await;

        let status = get_json(&client, &format!("{}/api/v1/mesh/status", mesh.admin_url)).await;
        assert_eq!(status["config_sync_state"], "disabled");
        assert!(status["config_revision"].is_null());
        assert!(status["config_last_error"].is_null());

        let prot = get_json(
            &client,
            &format!("{}/api/v1/mesh/protection", mesh.admin_url),
        )
        .await;
        assert_eq!(prot["policy_source"], "local");
        assert!(prot["policy_revision"].is_null());

        let metrics = get_text(&client, &format!("{}/metrics", mesh.admin_url)).await;
        assert_metric_line(&metrics, "velox_mesh_config_sync_state -1");
        assert_eq!(
            mock_cfg.control().request_count(),
            0,
            "关闭 config_center 时不得向配置中心发起任何请求"
        );
    }

    // 2. 开启形态：实时热更新限流策略
    let clock = Arc::new(MockClock::new());
    let protection = Arc::new(ProtectionManager::with_clock(
        ProtectionConfig::default(),
        LoadBalancerStrategy::RoundRobin,
        clock,
    ));
    let enabled_cfg = ConfigCenterConfig {
        enabled: true,
        endpoint: mock_cfg.base_url().to_string(),
        namespace: "velox-mesh".to_string(),
        policy_key: "governance".to_string(),
        watch_timeout_secs: 5,
        watch_backoff_base_ms: 50,
        watch_backoff_max_ms: 200,
        auth_token: String::new(),
    };
    let mesh = spawn_mesh_with_config_center(registry.base_url(), protection, enabled_cfg).await;

    let status_url = format!("{}/api/v1/mesh/status", mesh.admin_url);
    let prot_url = format!("{}/api/v1/mesh/protection", mesh.admin_url);
    let metrics_url = format!("{}/metrics", mesh.admin_url);

    // 等待首次 watch 建立连接
    wait_until(
        Duration::from_millis(500),
        "config watch 首连成功",
        || {
            let client = client.clone();
            let url = status_url.clone();
            async move {
                let st = get_json(&client, &url).await;
                st["config_sync_state"] == "connected"
            }
        },
    )
    .await;

    // 写入远端限流策略 qps=1, burst=1
    mock_cfg.control().set_value(
        "velox-mesh",
        "governance",
        rate_limit_policy_qps1_burst1("policy-svc"),
    );

    // 500ms 内热生效
    wait_until(
        Duration::from_millis(500),
        "500ms 内切换为 config_center 策略且 revision >= 1",
        || {
            let client = client.clone();
            let url = prot_url.clone();
            async move {
                let p = get_json(&client, &url).await;
                p["policy_source"] == "config_center"
                    && p["policy_revision"].as_u64().is_some_and(|r| r >= 1)
            }
        },
    )
    .await;

    // 连续 2 次数据面请求：第 1 次 200，第 2 次 429 rate_limited（MockClock 不推进无竞态）
    let proxy_url = format!("{}/proxy/policy-svc/v1/ping", mesh.inbound_url);
    let r1 = client.get(&proxy_url).send().await.expect("请求 1 失败");
    assert_eq!(r1.status(), StatusCode::OK);

    let r2 = client.get(&proxy_url).send().await.expect("请求 2 失败");
    assert_eq!(r2.status(), StatusCode::TOO_MANY_REQUESTS);
    let body2: Value = r2.json().await.expect("解析 429 JSON 失败");
    assert_eq!(body2["code"], "rate_limited");

    let metrics = get_text(&client, &metrics_url).await;
    assert_metric_line(&metrics, "velox_mesh_config_sync_state 1");
}

/// TC-2.2（AC-3）：
/// - 承接已生效远端限流策略，写入非法阈值（`failure_rate_threshold=2.0`）→ 拒绝切换、
///   `config_last_error` 非空、`velox_mesh_config_sync_rejections_total 1`、旧限流策略持续有效；
/// - 删除 `velox-mesh/governance` → 500ms 内回退本地基线（`policy_source="local"`），限流解除连发 3 次全 200。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc2_2_invalid_remote_policy_rejected_and_delete_falls_back_to_local() {
    init_test_tracing();

    let registry = MockRegistryServer::start().await;
    let mock_cfg = MockConfigServer::start().await;
    let upstream = MockUpstreamServer::start("dp-up").await;
    registry.control().set_service_instances(
        "policy-svc",
        vec![MockInstance::healthy(
            "policy-svc",
            upstream.address(),
            upstream.port(),
        )],
    );

    mock_cfg.control().set_value(
        "velox-mesh",
        "governance",
        rate_limit_policy_qps1_burst1("policy-svc"),
    );

    let clock = Arc::new(MockClock::new());
    let protection = Arc::new(ProtectionManager::with_clock(
        ProtectionConfig::default(),
        LoadBalancerStrategy::RoundRobin,
        clock,
    ));
    let cfg_center = ConfigCenterConfig {
        enabled: true,
        endpoint: mock_cfg.base_url().to_string(),
        namespace: "velox-mesh".to_string(),
        policy_key: "governance".to_string(),
        watch_timeout_secs: 5,
        watch_backoff_base_ms: 50,
        watch_backoff_max_ms: 200,
        auth_token: String::new(),
    };
    let mesh = spawn_mesh_with_config_center(registry.base_url(), protection, cfg_center).await;

    let client = http_client();
    let status_url = format!("{}/api/v1/mesh/status", mesh.admin_url);
    let prot_url = format!("{}/api/v1/mesh/protection", mesh.admin_url);
    let metrics_url = format!("{}/metrics", mesh.admin_url);
    let proxy_url = format!("{}/proxy/policy-svc/v1/check", mesh.inbound_url);

    // 1. 等待合法远端限流策略生效
    wait_until(
        Duration::from_millis(500),
        "初始远端限流策略生效",
        || {
            let client = client.clone();
            let url = prot_url.clone();
            async move {
                let p = get_json(&client, &url).await;
                p["policy_source"] == "config_center"
                    && p["policy_revision"].as_u64().is_some_and(|r| r >= 1)
            }
        },
    )
    .await;
    let applied_rev = get_json(&client, &prot_url).await["policy_revision"]
        .as_u64()
        .expect("应存在已生效 policy_revision");

    // 2. 写入非法远端配置（failure_rate_threshold=2.0 越界）
    mock_cfg.control().set_value(
        "velox-mesh",
        "governance",
        json!({
            "protection": {
                "default": {
                    "circuit_breaker": {
                        "enabled": true,
                        "failure_rate_threshold": 2.0
                    }
                }
            }
        }),
    );

    wait_until(
        Duration::from_millis(500),
        "等待非法策略 revision 同步并记录 config_last_error",
        || {
            let client = client.clone();
            let url = status_url.clone();
            async move {
                let st = get_json(&client, &url).await;
                st["config_revision"]
                    .as_u64()
                    .is_some_and(|r| r > applied_rev)
                    && st["config_last_error"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
            }
        },
    )
    .await;

    let status = get_json(&client, &status_url).await;
    assert_eq!(status["config_sync_state"], "connected");
    assert!(
        status["config_last_error"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "非法策略拒绝后 config_last_error 必须非空：{status}"
    );

    let metrics = get_text(&client, &metrics_url).await;
    assert_metric_line(&metrics, "velox_mesh_config_sync_rejections_total 1");

    // 确认已生效的 revision 未被破坏，先前限流策略继续拦截数据面
    let prot_after_bad = get_json(&client, &prot_url).await;
    assert_eq!(prot_after_bad["policy_source"], "config_center");
    assert_eq!(
        prot_after_bad["policy_revision"].as_u64(),
        Some(applied_rev)
    );

    let r1 = client.get(&proxy_url).send().await.expect("请求 1 失败");
    assert_eq!(r1.status(), StatusCode::OK);
    let r2 = client.get(&proxy_url).send().await.expect("请求 2 失败");
    assert_eq!(
        r2.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "坏配置被拒绝后，原有远端限流策略必须保持生效"
    );
    let body2: Value = r2.json().await.expect("解析 429 JSON 失败");
    assert_eq!(body2["code"], "rate_limited");

    // 3. 删除 velox-mesh/governance → 500ms 内回退本地基线（限流解除）
    mock_cfg.control().remove("velox-mesh", "governance");

    wait_until(
        Duration::from_millis(500),
        "删除策略键后 500ms 内回退本地基线",
        || {
            let client = client.clone();
            let url = prot_url.clone();
            async move {
                let p = get_json(&client, &url).await;
                p["policy_source"] == "local" && p["policy_revision"].is_null()
            }
        },
    )
    .await;

    let status_after_del = get_json(&client, &status_url).await;
    assert_eq!(status_after_del["config_sync_state"], "connected");
    assert!(
        status_after_del["config_last_error"].is_null(),
        "回退本地基线成功后应清空 config_last_error"
    );

    // 不推进时钟连发 3 次全部 200（限流已解除）
    for idx in 1..=3 {
        let resp = client
            .get(&proxy_url)
            .send()
            .await
            .unwrap_or_else(|e| panic!("删除策略后第 {idx} 次请求失败：{e}"));
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "回退本地基线后第 {idx} 次请求应放行返回 200"
        );
    }
}

/// TC-2.3（AC-4）：
/// - 生效远端限流后注入 503 不可用 → `config_sync_state="degraded"`、`velox_mesh_config_sync_state 0`，
///   已生效限流策略持续保护数据面；
/// - 解除不可用并更新策略（解除限流 + 切换 LB 策略）→ 自动重连恢复 `connected` 并生效新策略；
/// - 发送 `shutdown` 信号确认挂起中的 watcher 任务在 1s 内干净退出。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc2_3_config_center_outage_degrade_recovery_and_graceful_shutdown() {
    init_test_tracing();

    let registry = MockRegistryServer::start().await;
    let mock_cfg = MockConfigServer::start().await;
    let upstream = MockUpstreamServer::start("dp-up").await;
    registry.control().set_service_instances(
        "policy-svc",
        vec![MockInstance::healthy(
            "policy-svc",
            upstream.address(),
            upstream.port(),
        )],
    );

    mock_cfg.control().set_value(
        "velox-mesh",
        "governance",
        rate_limit_policy_qps1_burst1("policy-svc"),
    );

    let clock = Arc::new(MockClock::new());
    let protection = Arc::new(ProtectionManager::with_clock(
        ProtectionConfig::default(),
        LoadBalancerStrategy::RoundRobin,
        clock,
    ));
    let cfg_center = ConfigCenterConfig {
        enabled: true,
        endpoint: mock_cfg.base_url().to_string(),
        namespace: "velox-mesh".to_string(),
        policy_key: "governance".to_string(),
        // 2s 长轮询窗口：既让 503 注入在 <=2s 内触发降级，又严格大于 1s 关停退出断言窗口
        watch_timeout_secs: 2,
        watch_backoff_base_ms: 50,
        watch_backoff_max_ms: 200,
        auth_token: String::new(),
    };
    let mut mesh = spawn_mesh_with_config_center(registry.base_url(), protection, cfg_center).await;

    let client = http_client();
    let status_url = format!("{}/api/v1/mesh/status", mesh.admin_url);
    let prot_url = format!("{}/api/v1/mesh/protection", mesh.admin_url);
    let metrics_url = format!("{}/metrics", mesh.admin_url);
    let proxy_url = format!("{}/proxy/policy-svc/v1/work", mesh.inbound_url);

    // 1. 等待远端限流策略生效
    wait_until(
        Duration::from_millis(500),
        "远端限流策略生效且处于 connected",
        || {
            let client = client.clone();
            let p_url = prot_url.clone();
            let s_url = status_url.clone();
            async move {
                let p = get_json(&client, &p_url).await;
                let s = get_json(&client, &s_url).await;
                p["policy_source"] == "config_center" && s["config_sync_state"] == "connected"
            }
        },
    )
    .await;

    // 2. 注入配置中心 503 故障 → 等待切入 degraded
    mock_cfg.control().set_unavailable(true);

    wait_until(
        Duration::from_secs(4),
        "注入 503 后 config_sync_state 应切换为 degraded",
        || {
            let client = client.clone();
            let url = status_url.clone();
            async move {
                let s = get_json(&client, &url).await;
                s["config_sync_state"] == "degraded"
            }
        },
    )
    .await;

    let metrics_degraded = get_text(&client, &metrics_url).await;
    assert_metric_line(&metrics_degraded, "velox_mesh_config_sync_state 0");

    // 降级期间，最后生效的远端限流策略持续保护数据面
    let r1 = client
        .get(&proxy_url)
        .send()
        .await
        .expect("降级期请求 1 失败");
    assert_eq!(r1.status(), StatusCode::OK);
    let r2 = client
        .get(&proxy_url)
        .send()
        .await
        .expect("降级期请求 2 失败");
    assert_eq!(
        r2.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "配置中心降级期间，先前生效的限流策略必须继续拦截"
    );
    let body2: Value = r2.json().await.expect("解析 429 JSON 失败");
    assert_eq!(body2["code"], "rate_limited");

    // 3. 更新策略（解除限流 + 切换 LB 策略为 least_connections）并解除 503 → 自动重连恢复
    let rev_before_update = mock_cfg.control().current_revision();
    mock_cfg.control().set_value(
        "velox-mesh",
        "governance",
        json!({
            "load_balancer": {
                "strategy": "least_connections"
            },
            "protection": {
                "services": {
                    "policy-svc": {
                        "rate_limit": {
                            "enabled": false
                        }
                    }
                }
            }
        }),
    );
    mock_cfg.control().set_unavailable(false);

    wait_until(
        Duration::from_secs(2),
        "恢复后自动重连转 connected 并生效新 LB 与解除限流策略",
        || {
            let client = client.clone();
            let p_url = prot_url.clone();
            let s_url = status_url.clone();
            async move {
                let s = get_json(&client, &s_url).await;
                let p = get_json(&client, &p_url).await;
                s["config_sync_state"] == "connected"
                    && s["config_last_error"].is_null()
                    && p["policy_source"] == "config_center"
                    && p["policy_revision"]
                        .as_u64()
                        .is_some_and(|r| r > rev_before_update)
                    && p["default_lb_strategy"] == "least_connections"
            }
        },
    )
    .await;

    let metrics_recovered = get_text(&client, &metrics_url).await;
    assert_metric_line(&metrics_recovered, "velox_mesh_config_sync_state 1");

    // 新策略已解除限流，连续 3 次请求全部 200
    for idx in 1..=3 {
        let resp = client
            .get(&proxy_url)
            .send()
            .await
            .unwrap_or_else(|e| panic!("恢复后第 {idx} 次请求失败：{e}"));
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // 4. 优雅关停：挂起长轮询期间发送 shutdown 信号，watcher 须在 1s 内干净退出
    let watcher_handle = mesh
        .watcher_handle
        .take()
        .expect("启用 config_center 时应存在 watcher 任务句柄");
    let _ = mesh.shutdown_tx.send(true);
    let join_res = tokio::time::timeout(Duration::from_secs(1), watcher_handle)
        .await
        .expect("config watcher 未在 1s 内响应 shutdown 信号退出");
    join_res.expect("config watcher 任务异常 panic");
}
