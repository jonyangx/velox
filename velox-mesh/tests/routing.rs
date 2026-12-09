//! velox-mesh 同区优先与元数据灰度路由隔离 E2E 套件（010-draining-and-metadata-routing）。
//!
//! 全部本地回环 `127.0.0.1:0` + `.no_proxy()`，覆盖 AC-2 / AC-3：
//! - `tc2_1_preferred_zone_locality_and_fallback_on_draining`：
//!   同区优先（`preferred_zone="az-a"`）连续 6 次命中 `az-a`，摘流移除 `az-a` 后立即自动回退 `az-b`；
//! - `tc2_2_header_canary_declarative_rules_fallback_and_hot_reload`：
//!   请求头精确灰度（`X-Velox-Route-Version`、`X-Velox-Route-Match`）、`fallback_to_any` 两态语义、
//!   以及通过 `MockConfigServer` watch 热更新声明式路由规则在 500ms 内生效。

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tokio::sync::watch;
use uuid::Uuid;

use velox_common::test_support::init_test_tracing;
use velox_common::test_support::mocks::{
    MockConfigServer, MockInstance, MockRegistryServer, MockUpstreamServer,
};
use velox_mesh::api;
use velox_mesh::config::{
    ConfigCenterConfig, DiscoveryMode, LoadBalancerStrategy, PluginsConfig, ProtectionConfig,
    RoutingConfig,
};
use velox_mesh::discovery::{self, Discovery, WatchOptions};
use velox_mesh::policy_sync::{self, PolicySyncTracker};
use velox_mesh::protection::ProtectionManager;
use velox_mesh::proxy::{ROUTE_MATCH_HEADER, ROUTE_VERSION_HEADER};
use velox_mesh::{serve, MeshRuntime, MeshState};

struct InProcessRoutingMesh {
    inbound_url: String,
    admin_url: String,
    discovery: Arc<Discovery>,
    shutdown_tx: watch::Sender<bool>,
}

impl Drop for InProcessRoutingMesh {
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

fn mock_instance_with_meta(
    service: &str,
    address: &str,
    port: u16,
    metadata: &[(&str, &str)],
) -> MockInstance {
    let mut inst = MockInstance::healthy(service, address, port);
    inst.metadata = metadata
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect::<BTreeMap<_, _>>();
    inst
}

async fn spawn_routing_mesh(
    registry_endpoint: &str,
    preferred_zone: &str,
    routing: RoutingConfig,
    cfg_center: Option<ConfigCenterConfig>,
) -> InProcessRoutingMesh {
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
    discovery.set_discovery_mode(DiscoveryMode::Watch);
    let _ = discovery.refresh().await;

    let state = Arc::new(MeshState {
        discovery: Arc::clone(&discovery),
        http: proxy_http,
        started_at: Instant::now(),
    });

    let protection = Arc::new(ProtectionManager::with_routing(
        ProtectionConfig::default(),
        LoadBalancerStrategy::RoundRobin,
        preferred_zone.to_string(),
        routing,
    ));

    let policy_sync = match &cfg_center {
        Some(cc) if cc.enabled => PolicySyncTracker::enabled_initial(),
        _ => PolicySyncTracker::disabled(),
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

    // 启动 registry watch，确保摘流/健康态变化毫秒级同步到 mesh 快照与 metadata 缓存
    {
        let reg_watch_http = Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(10))
            .no_proxy()
            .build()
            .expect("构建 registry watch reqwest 客户端失败");
        let opts = WatchOptions {
            timeout: Duration::from_secs(5),
            backoff_base: Duration::from_millis(50),
            backoff_max: Duration::from_millis(200),
        };
        tokio::spawn(discovery::run_watcher(
            Arc::clone(&discovery),
            reg_watch_http,
            opts,
            shutdown_rx.clone(),
        ));
    }

    if let Some(cc) = cfg_center {
        if cc.enabled {
            let config_watch_http = Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(cc.watch_timeout_secs + 5))
                .no_proxy()
                .build()
                .expect("构建 config watch reqwest 客户端失败");
            tokio::spawn(policy_sync::run_config_watcher(
                cc,
                config_watch_http,
                protection,
                policy_sync,
                shutdown_rx.clone(),
            ));
        }
    }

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

    InProcessRoutingMesh {
        inbound_url: format!("http://{inbound_addr}"),
        admin_url: format!("http://{admin_addr}"),
        discovery,
        shutdown_tx,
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

/// TC-2.1（AC-2）：
/// - 配置 `preferred_zone="az-a"`，注册 `az-a` 与 `az-b` 两个健康实例 → 连续 6 次请求全命中 `az-a`；
/// - 经快照将 `az-a` 摘流（`healthy=false` 模拟 `draining`）→ 立刻自动回退，后续请求全命中 `az-b`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc2_1_preferred_zone_locality_and_fallback_on_draining() {
    init_test_tracing();

    let registry = MockRegistryServer::start().await;
    let up_a = MockUpstreamServer::start("az-a").await;
    let up_b = MockUpstreamServer::start("az-b").await;

    let inst_a =
        mock_instance_with_meta("zone-svc", up_a.address(), up_a.port(), &[("zone", "az-a")]);
    let inst_b =
        mock_instance_with_meta("zone-svc", up_b.address(), up_b.port(), &[("zone", "az-b")]);
    let inst_a_id = Uuid::parse_str(&inst_a.id).expect("合法 UUID");

    registry
        .control()
        .set_service_instances("zone-svc", vec![inst_a.clone(), inst_b.clone()]);

    let mesh =
        spawn_routing_mesh(registry.base_url(), "az-a", RoutingConfig::default(), None).await;
    let client = http_client();
    let proxy_url = format!("{}/proxy/zone-svc/v1/ping", mesh.inbound_url);

    // 1. 两个可用区均健康：连续 6 次请求全命中 az-a
    for idx in 1..=6 {
        let body = get_json(&client, &proxy_url).await;
        assert_eq!(
            body["tag"], "az-a",
            "同区优先开启时第 {idx} 次请求应命中 az-a，实际：{body}"
        );
    }
    assert_eq!(up_a.control().request_count(), 6);
    assert_eq!(up_b.control().request_count(), 0);

    // 2. 模拟 az-a 摘流（healthy=false 被 watch 排除出健康集合并清理 metadata）
    let mut draining_a = inst_a;
    draining_a.healthy = false;
    registry
        .control()
        .set_service_instances("zone-svc", vec![draining_a, inst_b]);

    let disc = Arc::clone(&mesh.discovery);
    wait_until(
        Duration::from_millis(500),
        "az-a 摘流后快照仅剩 az-b 且清理 az-a 元数据",
        || {
            let disc = Arc::clone(&disc);
            async move {
                let snap = disc.snapshot();
                let count = snap.services.get("zone-svc").map_or(0, Vec::len);
                count == 1 && disc.instance_metadata(inst_a_id).is_none()
            }
        },
    )
    .await;

    // 3. 立刻自动回退跨区全命中 az-b
    for idx in 1..=4 {
        let body = get_json(&client, &proxy_url).await;
        assert_eq!(
            body["tag"], "az-b",
            "az-a 摘流后第 {idx} 次请求应自动回退命中 az-b，实际：{body}"
        );
    }
    assert_eq!(up_a.control().request_count(), 6);
    assert_eq!(up_b.control().request_count(), 4);
}

/// TC-2.2（AC-3）：
/// - 注册 `v1(env=stable)` 与 `v2(env=canary)` 实例：
///   - `X-Velox-Route-Version: v2` 精确命中 v2；
///   - `X-Velox-Route-Match: env=canary,version=v2` 精确命中 v2；
///   - `X-Velox-Route-Version: v99` 在 `fallback_to_any=true` 时回退健康实例返 200；
/// - 通过 `MockConfigServer` watch 热更新下发声明式 `routing` 规则（`x-canary: true -> version=v2`,
///   `fallback_to_any=false`），500ms 内无需重启即生效：
///   - 带 `x-canary: true` 的流量全量路由到 v2；
///   - `X-Velox-Route-Version: v99` 在 `fallback_to_any=false` 时返 404 `no_healthy_instance`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc2_2_header_canary_declarative_rules_fallback_and_hot_reload() {
    init_test_tracing();

    let registry = MockRegistryServer::start().await;
    let mock_cfg = MockConfigServer::start().await;
    let up_v1 = MockUpstreamServer::start("v1").await;
    let up_v2 = MockUpstreamServer::start("v2").await;

    let inst_v1 = mock_instance_with_meta(
        "canary-svc",
        up_v1.address(),
        up_v1.port(),
        &[("version", "v1"), ("env", "stable")],
    );
    let inst_v2 = mock_instance_with_meta(
        "canary-svc",
        up_v2.address(),
        up_v2.port(),
        &[("version", "v2"), ("env", "canary")],
    );
    registry
        .control()
        .set_service_instances("canary-svc", vec![inst_v1, inst_v2]);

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
    let mesh = spawn_routing_mesh(
        registry.base_url(),
        "",
        RoutingConfig::default(),
        Some(cfg_center),
    )
    .await;

    let client = http_client();
    let status_url = format!("{}/api/v1/mesh/status", mesh.admin_url);
    let prot_url = format!("{}/api/v1/mesh/protection", mesh.admin_url);
    let proxy_url = format!("{}/proxy/canary-svc/v1/work", mesh.inbound_url);

    // 等待 config watch 首连成功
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

    // 1. X-Velox-Route-Version: v2 精确命中 v2
    for idx in 1..=4 {
        let resp = client
            .get(&proxy_url)
            .header(ROUTE_VERSION_HEADER, "v2")
            .send()
            .await
            .unwrap_or_else(|e| panic!("版本路由第 {idx} 次请求失败：{e}"));
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.expect("解析响应 JSON 失败");
        assert_eq!(body["tag"], "v2", "第 {idx} 次请求应精确命中 v2");
    }

    // 2. X-Velox-Route-Match: env=canary,version=v2 精确命中 v2
    for idx in 1..=4 {
        let resp = client
            .get(&proxy_url)
            .header(ROUTE_MATCH_HEADER, "env=canary,version=v2")
            .send()
            .await
            .unwrap_or_else(|e| panic!("标签匹配第 {idx} 次请求失败：{e}"));
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.expect("解析响应 JSON 失败");
        assert_eq!(body["tag"], "v2", "第 {idx} 次多标签匹配请求应精确命中 v2");
    }

    // 3. 默认 fallback_to_any=true：无匹配版本 v99 时自动回退健康实例返 200
    let fallback_resp = client
        .get(&proxy_url)
        .header(ROUTE_VERSION_HEADER, "v99")
        .send()
        .await
        .expect("fallback_to_any=true 请求失败");
    assert_eq!(
        fallback_resp.status(),
        StatusCode::OK,
        "fallback_to_any=true 时无匹配标签应回退健康实例返回 200"
    );

    // 4. 通过 MockConfigServer watch 热更新下发声明式路由规则（x-canary: true -> version=v2, fallback_to_any=false）
    mock_cfg.control().set_value(
        "velox-mesh",
        "governance",
        json!({
            "routing": {
                "services": {
                    "canary-svc": {
                        "fallback_to_any": false,
                        "rules": [
                            {
                                "header": "x-canary",
                                "value": "true",
                                "match_labels": {
                                    "version": "v2"
                                }
                            }
                        ]
                    }
                }
            }
        }),
    );

    // 500ms 内热生效
    wait_until(
        Duration::from_millis(500),
        "500ms 内热更新声明式路由规则生效",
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

    // 5. 无需重启：带 x-canary: true 的流量全量路由到 v2
    let v1_before_canary = up_v1.control().request_count();
    let v2_before_canary = up_v2.control().request_count();
    for idx in 1..=6 {
        let resp = client
            .get(&proxy_url)
            .header("x-canary", "true")
            .send()
            .await
            .unwrap_or_else(|e| panic!("热更新后灰度第 {idx} 次请求失败：{e}"));
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.expect("解析响应 JSON 失败");
        assert_eq!(
            body["tag"], "v2",
            "热更新后带 x-canary: true 的第 {idx} 次请求应全部命中 v2"
        );
    }
    assert_eq!(up_v1.control().request_count(), v1_before_canary);
    assert_eq!(up_v2.control().request_count(), v2_before_canary + 6);

    // 6. 热更新后 fallback_to_any=false：无匹配标签 X-Velox-Route-Version: v99 返 404 no_healthy_instance
    let strict_resp = client
        .get(&proxy_url)
        .header(ROUTE_VERSION_HEADER, "v99")
        .send()
        .await
        .expect("fallback_to_any=false 请求失败");
    assert_eq!(
        strict_resp.status(),
        StatusCode::NOT_FOUND,
        "fallback_to_any=false 且无匹配实例时应返回 404"
    );
    let err_body: Value = strict_resp.json().await.expect("解析 404 JSON 失败");
    assert_eq!(err_body["code"], "no_healthy_instance");
}
