//! velox-mesh 流量韧性保护与负载均衡升级隔离 E2E 测试套件（005-mesh-resilience-watch）。
//!
//! 隔离边界（全部本地回环 `127.0.0.1:0`，严禁固定端口与外部真实子系统）：
//! - `velox-registry` → [`MockRegistryServer`]（本地真端口 + 权重 metadata 下发）；
//! - 业务上游 → [`MockUpstreamServer`] 与本地门闩/分段 SSE 假上游；
//! - 时间控制 → 保护层注入 [`MockClock`] 消除令牌桶/滑动窗口/摘除冷却对 wall-clock 的抖动。

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::StatusCode;
use axum::routing::{any, get};
use axum::{Json, Router};
use reqwest::Client;
use serde_json::{json, Value};
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

use velox_common::test_support::init_test_tracing;
use velox_common::test_support::mocks::{MockInstance, MockRegistryServer, MockUpstreamServer};
use velox_mesh::api;
use velox_mesh::config::{
    CircuitBreakerOverride, LoadBalancerStrategy, OutlierDetectionOverride, PluginsConfig,
    ProtectionConfig, RateLimitOverride, RetryOverride, ServiceProtectionOverride,
};
use velox_mesh::discovery::{Discovery, Endpoint, Snapshot};
use velox_mesh::protection::{Clock, MockClock, ProtectionManager};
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

/// 在进程内真端口（`127.0.0.1:0`）装配带自定义 [`ProtectionManager`] 与超时的完整 `velox-mesh`。
async fn spawn_protection_mesh(
    registry_endpoint: &str,
    protection: Arc<ProtectionManager>,
    request_timeout: Duration,
    stream_idle_timeout: Duration,
) -> InProcessMesh {
    let control_http = Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .build()
        .unwrap();
    let proxy_http = Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(request_timeout.max(Duration::from_secs(5)))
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
    let rt = MeshRuntime::assemble_with_protection(
        Arc::clone(&state),
        &PluginsConfig::default(),
        protection,
        request_timeout,
        stream_idle_timeout,
    )
    .expect("MeshRuntime::assemble_with_protection 失败");

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    rt.plugins.attach_shutdown(shutdown_rx.clone());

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

/// 查询管理面 `GET /api/v1/mesh/protection` 并提取指定服务节点。
async fn fetch_service_protection(client: &Client, admin_url: &str, service: &str) -> Value {
    let body: Value = client
        .get(format!("{admin_url}/api/v1/mesh/protection"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    body["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["service"] == service)
        .cloned()
        .unwrap_or_else(|| panic!("管理面保护快照未找到服务 '{service}'：{body}"))
}

/// 轮询等待管理面 `rate_limit.inflight` 达到目标值（避免依赖固定 sleep）。
async fn wait_for_inflight(
    client: &Client,
    admin_url: &str,
    service: &str,
    expected: u64,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    loop {
        let view = fetch_service_protection(client, admin_url, service).await;
        let current = view["rate_limit"]["inflight"].as_u64().unwrap();
        if current == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "等待服务 '{service}' inflight={expected} 超时，当前为 {current}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 本地可门闩阻塞的假上游（用于并发上限与 `least_connections` 确定性测试）。
struct GatedUpstream {
    port: u16,
    arrived_rx: watch::Receiver<usize>,
    release_tx: watch::Sender<bool>,
    requests: Arc<AtomicUsize>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl GatedUpstream {
    async fn start(tag: &'static str) -> Self {
        let (arrived_tx, arrived_rx) = watch::channel(0usize);
        let (release_tx, release_rx) = watch::channel(false);
        let requests = Arc::new(AtomicUsize::new(0));

        let req_counter = Arc::clone(&requests);
        let app = Router::new().route(
            "/{*rest}",
            any(move || {
                let req_counter = Arc::clone(&req_counter);
                let arrived_tx = arrived_tx.clone();
                let mut release_rx = release_rx.clone();
                async move {
                    let count = req_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = arrived_tx.send(count);
                    let _ = release_rx.wait_for(|&released| released).await;
                    (StatusCode::OK, Json(json!({ "tag": tag })))
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        Self {
            port,
            arrived_rx,
            release_tx,
            requests,
            shutdown_tx: Some(shutdown_tx),
        }
    }

    fn address(&self) -> &'static str {
        "127.0.0.1"
    }

    fn port(&self) -> u16 {
        self.port
    }

    fn request_count(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    async fn wait_arrived(&mut self, target: usize) {
        tokio::time::timeout(
            Duration::from_secs(5),
            self.arrived_rx.wait_for(|&n| n >= target),
        )
        .await
        .expect("等待请求到达门闩上游超时")
        .expect("arrived watch 通道异常关闭");
    }

    fn release(&self) {
        let _ = self.release_tx.send(true);
    }
}

impl Drop for GatedUpstream {
    fn drop(&mut self) {
        let _ = self.release_tx.send(true);
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// 本地分段 SSE 假上游：`/sse` 立即发首帧后持续保活挂起直至客户端断连；`/ping` 立即返 200。
struct SseUpstream {
    port: u16,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl SseUpstream {
    async fn start() -> Self {
        let app = Router::new()
            .route(
                "/sse",
                get(|| async {
                    let stream = futures::stream::unfold(0u64, |seq| async move {
                        if seq == 0 {
                            Some((
                                Ok::<Bytes, std::io::Error>(Bytes::from_static(
                                    b"event: msg\ndata: frame-1\n\n",
                                )),
                                1,
                            ))
                        } else {
                            tokio::time::sleep(Duration::from_millis(40)).await;
                            Some((
                                Ok::<Bytes, std::io::Error>(Bytes::from_static(b": ping\n\n")),
                                seq + 1,
                            ))
                        }
                    });
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        Body::from_stream(stream),
                    )
                }),
            )
            .route(
                "/ping",
                get(|| async { (StatusCode::OK, Json(json!({ "ok": true }))) }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        Self {
            port,
            shutdown_tx: Some(shutdown_tx),
        }
    }

    fn address(&self) -> &'static str {
        "127.0.0.1"
    }

    fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for SseUpstream {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

// ============================================================================
// 1. TC-1.2：QPS 令牌桶限流（429 rate_limited + Retry-After + 上游零新增请求）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc1_2_rate_limit_qps_429_and_zero_upstream() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let upstream = MockUpstreamServer::start("RL-UP").await;
    mock_reg.control().set_service_instances(
        "rl-svc",
        vec![MockInstance::healthy(
            "rl-svc",
            upstream.address(),
            upstream.port(),
        )],
    );

    let mut cfg = ProtectionConfig::default();
    cfg.services.insert(
        "rl-svc".to_string(),
        ServiceProtectionOverride {
            rate_limit: Some(RateLimitOverride {
                enabled: Some(true),
                qps: Some(2),
                burst: Some(2),
                max_concurrent: Some(0),
            }),
            ..ServiceProtectionOverride::default()
        },
    );
    let clock: Arc<dyn Clock> = Arc::new(MockClock::new());
    let protection = Arc::new(ProtectionManager::with_clock(
        cfg,
        LoadBalancerStrategy::RoundRobin,
        clock,
    ));

    let mesh = spawn_protection_mesh(
        mock_reg.base_url(),
        protection,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .await;
    let client = http_client();

    for i in 0..4 {
        let resp = client
            .get(format!("{}/proxy/rl-svc/ping", mesh.inbound_url))
            .send()
            .await
            .unwrap();
        if i < 2 {
            assert_eq!(resp.status(), StatusCode::OK, "前 2 次应放行");
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["tag"], "RL-UP");
        } else {
            assert_eq!(
                resp.status(),
                StatusCode::TOO_MANY_REQUESTS,
                "第 {} 次应触发 429 限流",
                i + 1
            );
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .expect("429 响应必须携带 Retry-After 头");
            assert!(
                retry_after.parse::<u64>().unwrap_or(0) >= 1,
                "Retry-After 应 >= 1，实际为 {retry_after}"
            );
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["code"], "rate_limited");
        }
    }

    assert_eq!(
        upstream.control().request_count(),
        2,
        "被限流拒绝的请求不得触达上游"
    );
    let view = fetch_service_protection(&client, &mesh.admin_url, "rl-svc").await;
    assert_eq!(view["rate_limit"]["rejected_total"], 2);
}

// ============================================================================
// 2. TC-1.3：最大并发限流、在途占满拒流与放行后恢复
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc1_3_rate_limit_max_concurrent_and_recovery() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let mut gated = GatedUpstream::start("GATED").await;
    mock_reg.control().set_service_instances(
        "conc-svc",
        vec![MockInstance::healthy(
            "conc-svc",
            gated.address(),
            gated.port(),
        )],
    );

    let mut cfg = ProtectionConfig::default();
    cfg.services.insert(
        "conc-svc".to_string(),
        ServiceProtectionOverride {
            rate_limit: Some(RateLimitOverride {
                enabled: Some(true),
                qps: Some(0),
                burst: Some(0),
                max_concurrent: Some(2),
            }),
            ..ServiceProtectionOverride::default()
        },
    );
    let protection = Arc::new(ProtectionManager::new(
        cfg,
        LoadBalancerStrategy::RoundRobin,
    ));
    let mesh = spawn_protection_mesh(
        mock_reg.base_url(),
        protection,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .await;
    let client = http_client();

    // 启动 2 个并发在途请求，卡在门闩上游
    let url = format!("{}/proxy/conc-svc/work", mesh.inbound_url);
    let h1 = {
        let c = client.clone();
        let u = url.clone();
        tokio::spawn(async move { c.get(u).send().await.unwrap() })
    };
    let h2 = {
        let c = client.clone();
        let u = url.clone();
        tokio::spawn(async move { c.get(u).send().await.unwrap() })
    };
    gated.wait_arrived(2).await;

    let busy_view = fetch_service_protection(&client, &mesh.admin_url, "conc-svc").await;
    assert_eq!(busy_view["rate_limit"]["inflight"], 2);

    // 第 3 个并发请求立即触发 429 rate_limited
    let third = client.get(&url).send().await.unwrap();
    assert_eq!(third.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(third.headers().get("retry-after").is_some());
    assert_eq!(third.json::<Value>().await.unwrap()["code"], "rate_limited");
    assert_eq!(gated.request_count(), 2, "第 3 个被限流请求不得触达上游");

    // 放行前 2 个并读完响应体
    gated.release();
    let r1 = h1.await.unwrap();
    let r2 = h2.await.unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r1.json::<Value>().await.unwrap()["tag"], "GATED");
    assert_eq!(r2.json::<Value>().await.unwrap()["tag"], "GATED");

    wait_for_inflight(
        &client,
        &mesh.admin_url,
        "conc-svc",
        0,
        Duration::from_secs(3),
    )
    .await;

    // 第 4 个请求恢复 200
    let fourth = client.get(&url).send().await.unwrap();
    assert_eq!(fourth.status(), StatusCode::OK);
    assert_eq!(fourth.json::<Value>().await.unwrap()["tag"], "GATED");
    wait_for_inflight(
        &client,
        &mesh.admin_url,
        "conc-svc",
        0,
        Duration::from_secs(3),
    )
    .await;
}

// ============================================================================
// 3. TC-1.4：流式 SSE 并发许可随客户端断开确定性归还
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc1_4_streaming_concurrency_permit_released_on_disconnect() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let sse_up = SseUpstream::start().await;
    mock_reg.control().set_service_instances(
        "sse-svc",
        vec![MockInstance::healthy(
            "sse-svc",
            sse_up.address(),
            sse_up.port(),
        )],
    );

    let mut cfg = ProtectionConfig::default();
    cfg.services.insert(
        "sse-svc".to_string(),
        ServiceProtectionOverride {
            rate_limit: Some(RateLimitOverride {
                enabled: Some(true),
                qps: Some(0),
                burst: Some(0),
                max_concurrent: Some(1),
            }),
            ..ServiceProtectionOverride::default()
        },
    );
    let protection = Arc::new(ProtectionManager::new(
        cfg,
        LoadBalancerStrategy::RoundRobin,
    ));
    let mesh = spawn_protection_mesh(
        mock_reg.base_url(),
        protection,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .await;
    let client = http_client();

    // ① 发起 SSE 流请求并读到首帧，保持流未结束
    let stream_client = Client::builder().no_proxy().build().unwrap();
    let mut sse_resp = stream_client
        .get(format!("{}/proxy/sse-svc/sse", mesh.inbound_url))
        .header("accept", "text/event-stream")
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let first_chunk = tokio::time::timeout(Duration::from_secs(3), sse_resp.chunk())
        .await
        .expect("读取 SSE 首帧超时")
        .unwrap()
        .expect("SSE 首帧不应为空");
    assert!(
        String::from_utf8_lossy(&first_chunk).contains("frame-1"),
        "首帧应包含 frame-1"
    );

    // 流未结束期间，许可不得提前释放 → 第 2 个请求返回 429 rate_limited
    let second = client
        .get(format!("{}/proxy/sse-svc/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        second.json::<Value>().await.unwrap()["code"],
        "rate_limited"
    );
    let busy = fetch_service_protection(&client, &mesh.admin_url, "sse-svc").await;
    assert_eq!(busy["rate_limit"]["inflight"], 1);

    // ② 客户端主动断开/丢弃流响应体 → 并发许可确定性归还
    drop(sse_resp);
    drop(stream_client);

    wait_for_inflight(
        &client,
        &mesh.admin_url,
        "sse-svc",
        0,
        Duration::from_secs(3),
    )
    .await;

    // 第 3 个请求恢复 200，且结束后 inflight == 0
    let third = client
        .get(format!("{}/proxy/sse-svc/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(third.status(), StatusCode::OK);
    let _ = third.bytes().await.unwrap();
    wait_for_inflight(
        &client,
        &mesh.admin_url,
        "sse-svc",
        0,
        Duration::from_secs(3),
    )
    .await;
}

// ============================================================================
// 4. TC-2.3：熔断失败归因（4xx 与本地 429 不计失败，5xx 触发 Open 拒流）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc2_3_circuit_breaker_attribution_and_open_rejection() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let up_cb = MockUpstreamServer::start("CB-UP").await;
    let up_rl = MockUpstreamServer::start("RL-CB-UP").await;
    mock_reg.control().set_services(BTreeMap::from([
        (
            "cb-svc".to_string(),
            vec![MockInstance::healthy(
                "cb-svc",
                up_cb.address(),
                up_cb.port(),
            )],
        ),
        (
            "rl-cb-svc".to_string(),
            vec![MockInstance::healthy(
                "rl-cb-svc",
                up_rl.address(),
                up_rl.port(),
            )],
        ),
    ]));

    let mut cfg = ProtectionConfig::default();
    cfg.services.insert(
        "cb-svc".to_string(),
        ServiceProtectionOverride {
            rate_limit: Some(RateLimitOverride {
                enabled: Some(true),
                qps: Some(100),
                burst: Some(100),
                max_concurrent: Some(0),
            }),
            circuit_breaker: Some(CircuitBreakerOverride {
                enabled: Some(true),
                window_secs: Some(30),
                min_requests: Some(5),
                failure_rate_threshold: Some(0.5),
                open_duration_secs: Some(30),
                half_open_max_probes: Some(2),
            }),
            ..ServiceProtectionOverride::default()
        },
    );
    cfg.services.insert(
        "rl-cb-svc".to_string(),
        ServiceProtectionOverride {
            rate_limit: Some(RateLimitOverride {
                enabled: Some(true),
                qps: Some(1),
                burst: Some(1),
                max_concurrent: Some(0),
            }),
            circuit_breaker: Some(CircuitBreakerOverride {
                enabled: Some(true),
                window_secs: Some(30),
                min_requests: Some(5),
                failure_rate_threshold: Some(0.5),
                open_duration_secs: Some(30),
                half_open_max_probes: Some(2),
            }),
            ..ServiceProtectionOverride::default()
        },
    );

    let mock_clock = Arc::new(MockClock::new());
    let clock_dyn: Arc<dyn Clock> = mock_clock.clone();
    let protection = Arc::new(ProtectionManager::with_clock(
        cfg,
        LoadBalancerStrategy::RoundRobin,
        clock_dyn,
    ));
    let mesh = spawn_protection_mesh(
        mock_reg.base_url(),
        protection,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .await;
    let client = http_client();

    // ① 上游连续返 10 次 400/404 → 熔断器保持 closed（window_failures == 0）
    for i in 0..10 {
        let status = if i % 2 == 0 {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::NOT_FOUND
        };
        up_cb.control().set_response_override(Some((
            status,
            "application/json".to_string(),
            r#"{"code":"client_err","message":"4xx"}"#.to_string(),
        )));
        let resp = client
            .get(format!("{}/proxy/cb-svc/check", mesh.inbound_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), status);
    }
    let after_4xx = fetch_service_protection(&client, &mesh.admin_url, "cb-svc").await;
    assert_eq!(after_4xx["circuit_breaker"]["state"], "closed");
    assert_eq!(after_4xx["circuit_breaker"]["window_requests"], 10);
    assert_eq!(after_4xx["circuit_breaker"]["window_failures"], 0);

    // ② 本地限流 429 不计入熔断统计窗口
    let ok_first = client
        .get(format!("{}/proxy/rl-cb-svc/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_first.status(), StatusCode::OK);
    for _ in 0..10 {
        let rej = client
            .get(format!("{}/proxy/rl-cb-svc/ping", mesh.inbound_url))
            .send()
            .await
            .unwrap();
        assert_eq!(rej.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(rej.json::<Value>().await.unwrap()["code"], "rate_limited");
    }
    let rl_cb_view = fetch_service_protection(&client, &mesh.admin_url, "rl-cb-svc").await;
    assert_eq!(rl_cb_view["circuit_breaker"]["state"], "closed");
    assert_eq!(rl_cb_view["circuit_breaker"]["window_requests"], 1);
    assert_eq!(rl_cb_view["circuit_breaker"]["window_failures"], 0);
    assert_eq!(rl_cb_view["rate_limit"]["rejected_total"], 10);

    // ③ 推进模拟时钟使前期 4xx 滑动窗口自然过期，再连续 5 次 500 → 切 open；第 6 次 503 circuit_open
    mock_clock.advance(Duration::from_secs(31));
    up_cb.control().set_response_override(None);
    up_cb.control().set_fail_500(true);
    let before_500 = up_cb.control().request_count();

    for _ in 0..5 {
        let resp = client
            .get(format!("{}/proxy/cb-svc/fail", mesh.inbound_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
    let opened = fetch_service_protection(&client, &mesh.admin_url, "cb-svc").await;
    assert_eq!(opened["circuit_breaker"]["state"], "open");
    assert_eq!(opened["circuit_breaker"]["window_requests"], 5);
    assert_eq!(opened["circuit_breaker"]["window_failures"], 5);

    let sixth = client
        .get(format!("{}/proxy/cb-svc/fail", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(sixth.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(sixth.json::<Value>().await.unwrap()["code"], "circuit_open");
    assert_eq!(
        up_cb.control().request_count() - before_500,
        5,
        "熔断开启后第 6 次请求不得触达上游，500 阶段上游计数应停在 5"
    );
}

// ============================================================================
// 5. TC-3.1 & TC-3.4：单故障实例异常摘除与快照更新清理离线实例状态
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc3_1_outlier_single_bad_instance_ejected_and_tc3_4_snapshot_cleanup() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let up_a = MockUpstreamServer::start("A").await;
    let up_b = MockUpstreamServer::start("B").await;
    let up_c = MockUpstreamServer::start("C").await;
    up_a.control().set_response_override(Some((
        StatusCode::BAD_GATEWAY,
        "text/plain".to_string(),
        "bad gateway".to_string(),
    )));

    let inst_a = MockInstance::healthy("outlier-svc", up_a.address(), up_a.port());
    let inst_b = MockInstance::healthy("outlier-svc", up_b.address(), up_b.port());
    let inst_c = MockInstance::healthy("outlier-svc", up_c.address(), up_c.port());
    let id_a = inst_a.id.clone();
    let uuid_b = Uuid::parse_str(&inst_b.id).unwrap();
    let uuid_c = Uuid::parse_str(&inst_c.id).unwrap();

    mock_reg
        .control()
        .set_service_instances("outlier-svc", vec![inst_a, inst_b, inst_c]);

    let mut cfg = ProtectionConfig::default();
    cfg.services.insert(
        "outlier-svc".to_string(),
        ServiceProtectionOverride {
            outlier_detection: Some(OutlierDetectionOverride {
                enabled: Some(true),
                consecutive_failures: Some(3),
                base_ejection_secs: Some(30),
                max_ejection_secs: Some(300),
                max_ejection_percent: Some(50),
            }),
            ..ServiceProtectionOverride::default()
        },
    );
    let clock: Arc<dyn Clock> = Arc::new(MockClock::new());
    let protection = Arc::new(ProtectionManager::with_clock(
        cfg,
        LoadBalancerStrategy::RoundRobin,
        clock,
    ));
    let mesh = spawn_protection_mesh(
        mock_reg.base_url(),
        protection,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .await;
    let client = http_client();

    // 3 实例轮询 9 次：A 连续失败 3 次后触发摘除
    for _ in 0..9 {
        let _ = client
            .get(format!("{}/proxy/outlier-svc/ping", mesh.inbound_url))
            .send()
            .await
            .unwrap();
    }
    assert_eq!(up_a.control().request_count(), 3);

    let view = fetch_service_protection(&client, &mesh.admin_url, "outlier-svc").await;
    let ejected = view["ejected_instances"].as_array().unwrap();
    assert_eq!(ejected.len(), 1);
    assert_eq!(ejected[0]["instance_id"], id_a);

    // 再发 10 次请求：全部命中 B/C，A 计数不再增加
    let mut b_hits = 0usize;
    let mut c_hits = 0usize;
    for _ in 0..10 {
        let resp = client
            .get(format!("{}/proxy/outlier-svc/ping", mesh.inbound_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        match body["tag"].as_str().unwrap() {
            "B" => b_hits += 1,
            "C" => c_hits += 1,
            other => panic!("摘除后不应再命中故障实例，实际命中 {other}"),
        }
    }
    assert_eq!(up_a.control().request_count(), 3, "A 被摘除后计数不得增加");
    assert!(b_hits > 0 && c_hits > 0, "流量应分布于健康实例 B/C");

    // TC-3.4：从快照移除 A，断言快照清理钩子同步清空 ejected_instances 中的 A
    let next_snapshot = Arc::new(Snapshot {
        services: BTreeMap::from([(
            "outlier-svc".to_string(),
            vec![
                Endpoint {
                    instance_id: uuid_b,
                    address: up_b.address().to_string(),
                    port: up_b.port(),
                },
                Endpoint {
                    instance_id: uuid_c,
                    address: up_c.address().to_string(),
                    port: up_c.port(),
                },
            ],
        )]),
        fetched_at: Some(Instant::now()),
    });
    mesh.rt.mesh.discovery.install_snapshot(next_snapshot);

    let after_cleanup = fetch_service_protection(&client, &mesh.admin_url, "outlier-svc").await;
    assert!(
        after_cleanup["ejected_instances"]
            .as_array()
            .unwrap()
            .is_empty(),
        "离线实例 A 应从 ejected_instances 中同步清理：{after_cleanup}"
    );
}

// ============================================================================
// 6. TC-3.3：Outlier Panic 阈值兜底防全摘
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc3_3_outlier_panic_threshold_fallback() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let up_a = MockUpstreamServer::start("A").await;
    let up_b = MockUpstreamServer::start("B").await;
    let bad_502 = Some((
        StatusCode::BAD_GATEWAY,
        "text/plain".to_string(),
        "upstream 502".to_string(),
    ));
    up_a.control().set_response_override(bad_502.clone());
    up_b.control().set_response_override(bad_502);

    mock_reg.control().set_service_instances(
        "panic-svc",
        vec![
            MockInstance::healthy("panic-svc", up_a.address(), up_a.port()),
            MockInstance::healthy("panic-svc", up_b.address(), up_b.port()),
        ],
    );

    let mut cfg = ProtectionConfig::default();
    cfg.services.insert(
        "panic-svc".to_string(),
        ServiceProtectionOverride {
            outlier_detection: Some(OutlierDetectionOverride {
                enabled: Some(true),
                consecutive_failures: Some(1),
                base_ejection_secs: Some(30),
                max_ejection_secs: Some(300),
                max_ejection_percent: Some(50),
            }),
            ..ServiceProtectionOverride::default()
        },
    );
    let mock_clock = Arc::new(MockClock::new());
    let clock_dyn: Arc<dyn Clock> = mock_clock.clone();
    let protection = Arc::new(ProtectionManager::with_clock(
        cfg,
        LoadBalancerStrategy::RoundRobin,
        clock_dyn,
    ));
    let mesh = spawn_protection_mesh(
        mock_reg.base_url(),
        protection,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .await;
    let client = http_client();

    // 第 1 次命中 A（502 → A 摘除）；推进 1s 后第 2 次命中 B（502 → B 摘除）
    let r1 = client
        .get(format!("{}/proxy/panic-svc/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::BAD_GATEWAY);

    mock_clock.advance(Duration::from_secs(1));
    let r2 = client
        .get(format!("{}/proxy/panic-svc/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::BAD_GATEWAY);

    let view = fetch_service_protection(&client, &mesh.admin_url, "panic-svc").await;
    assert_eq!(view["ejected_instances"].as_array().unwrap().len(), 2);

    // 两台均已触发失败摘除，后续请求仍由 Panic 兜底放行至少 1 实例，绝不返 404 no_healthy_instance
    let r3 = client
        .get(format!("{}/proxy/panic-svc/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r3.status(),
        StatusCode::BAD_GATEWAY,
        "Panic 兜底应放行至上游而非返回 no_healthy_instance"
    );
    assert_eq!(
        up_a.control().request_count() + up_b.control().request_count(),
        3
    );

    // 恢复 B（当前最快到期实例）后，Panic 兜底放行应成功拿到 200
    up_b.control().set_response_override(None);
    let r4 = client
        .get(format!("{}/proxy/panic-svc/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(r4.status(), StatusCode::OK);
    assert_eq!(r4.json::<Value>().await.unwrap()["tag"], "B");
}

// ============================================================================
// 7. TC-4.1 / TC-4.2 / TC-4.3：安全重试（GET 换实例成功 / POST 与 Streaming 禁重试）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc4_1_and_4_2_and_4_3_safe_retry_get_vs_post_and_streaming() {
    init_test_tracing();

    async fn setup_retry_env() -> (
        MockRegistryServer,
        MockUpstreamServer,
        MockUpstreamServer,
        InProcessMesh,
    ) {
        let mock_reg = MockRegistryServer::start().await;
        let up_a = MockUpstreamServer::start("A").await;
        let up_b = MockUpstreamServer::start("B").await;
        up_a.control().set_response_override(Some((
            StatusCode::SERVICE_UNAVAILABLE,
            "text/plain".to_string(),
            "unavailable".to_string(),
        )));
        mock_reg.control().set_service_instances(
            "retry-svc",
            vec![
                MockInstance::healthy("retry-svc", up_a.address(), up_a.port()),
                MockInstance::healthy("retry-svc", up_b.address(), up_b.port()),
            ],
        );
        let mut cfg = ProtectionConfig::default();
        cfg.services.insert(
            "retry-svc".to_string(),
            ServiceProtectionOverride {
                retry: Some(RetryOverride {
                    enabled: Some(true),
                    max_retries: Some(1),
                    ..RetryOverride::default()
                }),
                ..ServiceProtectionOverride::default()
            },
        );
        let protection = Arc::new(ProtectionManager::new(
            cfg,
            LoadBalancerStrategy::RoundRobin,
        ));
        let mesh = spawn_protection_mesh(
            mock_reg.base_url(),
            protection,
            Duration::from_secs(5),
            Duration::from_secs(10),
        )
        .await;
        (mock_reg, up_a, up_b, mesh)
    }

    let client = http_client();

    // TC-4.1：GET 首命中返 503 的 A，自动排除 A 并重试 B 返回 200
    {
        let (_reg, up_a, up_b, mesh) = setup_retry_env().await;
        let resp = client
            .get(format!("{}/proxy/retry-svc/item", mesh.inbound_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.json::<Value>().await.unwrap()["tag"], "B");
        assert_eq!(up_a.control().request_count(), 1);
        assert_eq!(up_b.control().request_count(), 1);
        let view = fetch_service_protection(&client, &mesh.admin_url, "retry-svc").await;
        assert!(view["retry"]["retries_total"].as_u64().unwrap() >= 1);
    }

    // TC-4.2：非幂等 POST 首命中 A 直接返回 503，不重试 B
    {
        let (_reg, up_a, up_b, mesh) = setup_retry_env().await;
        let resp = client
            .post(format!("{}/proxy/retry-svc/order", mesh.inbound_url))
            .body(r#"{"id":1}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(up_a.control().request_count(), 1);
        assert_eq!(up_b.control().request_count(), 0, "POST 绝不得跨实例重试");
        let view = fetch_service_protection(&client, &mesh.admin_url, "retry-svc").await;
        assert_eq!(view["retry"]["retries_total"], 0);
    }

    // TC-4.3：带 Accept: text/event-stream 的 Streaming GET 命中 A 直接返 503，不重试 B
    {
        let (_reg, up_a, up_b, mesh) = setup_retry_env().await;
        let resp = client
            .get(format!("{}/proxy/retry-svc/events", mesh.inbound_url))
            .header("accept", "text/event-stream")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(up_a.control().request_count(), 1);
        assert_eq!(
            up_b.control().request_count(),
            0,
            "Streaming 请求严禁跨实例重试"
        );
        let view = fetch_service_protection(&client, &mesh.admin_url, "retry-svc").await;
        assert_eq!(view["retry"]["retries_total"], 0);
    }
}

// ============================================================================
// 8. TC-4.5：重试严格受单请求总超时预算约束，不会无限拖长
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc4_5_retry_respects_total_request_timeout() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let up_a = MockUpstreamServer::start("SLOW-A").await;
    let up_b = MockUpstreamServer::start("SLOW-B").await;
    up_a.control().set_delay(Duration::from_millis(350));
    up_a.control().set_response_override(Some((
        StatusCode::SERVICE_UNAVAILABLE,
        "text/plain".to_string(),
        "slow 503".to_string(),
    )));
    up_b.control().set_delay(Duration::from_millis(300));

    mock_reg.control().set_service_instances(
        "timeout-svc",
        vec![
            MockInstance::healthy("timeout-svc", up_a.address(), up_a.port()),
            MockInstance::healthy("timeout-svc", up_b.address(), up_b.port()),
        ],
    );

    let mut cfg = ProtectionConfig::default();
    cfg.services.insert(
        "timeout-svc".to_string(),
        ServiceProtectionOverride {
            retry: Some(RetryOverride {
                enabled: Some(true),
                max_retries: Some(1),
                ..RetryOverride::default()
            }),
            ..ServiceProtectionOverride::default()
        },
    );
    let protection = Arc::new(ProtectionManager::new(
        cfg,
        LoadBalancerStrategy::RoundRobin,
    ));
    let mesh = spawn_protection_mesh(
        mock_reg.base_url(),
        protection,
        Duration::from_millis(400),
        Duration::from_secs(10),
    )
    .await;
    let client = http_client();

    let started = Instant::now();
    let resp = client
        .get(format!("{}/proxy/timeout-svc/slow", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert!(
        !resp.status().is_success(),
        "总超时 400ms 约束下不应等待 B 300ms 完成并返回 200，实际状态 {}",
        resp.status()
    );
    assert!(
        resp.status() == StatusCode::BAD_GATEWAY
            || resp.status() == StatusCode::SERVICE_UNAVAILABLE,
        "期望受总超时截断为 502/503，实际 {}",
        resp.status()
    );
    assert!(
        elapsed < Duration::from_millis(1200),
        "重试耗时应受总超时预算收敛在 1.2s 内，实际 {elapsed:?}"
    );
}

// ============================================================================
// 9. TC-5.1：least_connections 避开慢节点，释放后恢复均衡
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc5_1_least_connections_avoids_slow_instance() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let mut up_a = GatedUpstream::start("A").await;
    let up_b = MockUpstreamServer::start("B").await;

    let inst_a = MockInstance::healthy("lc-svc", up_a.address(), up_a.port());
    let inst_b = MockInstance::healthy("lc-svc", up_b.address(), up_b.port());

    // 先仅挂 A，确定性在 A 上制造 2 个在途慢请求
    mock_reg
        .control()
        .set_service_instances("lc-svc", vec![inst_a.clone()]);

    let protection = Arc::new(ProtectionManager::new(
        ProtectionConfig::default(),
        LoadBalancerStrategy::LeastConnections,
    ));
    let mesh = spawn_protection_mesh(
        mock_reg.base_url(),
        protection,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .await;
    let client = http_client();

    let slow_url = format!("{}/proxy/lc-svc/slow", mesh.inbound_url);
    let s1 = {
        let c = client.clone();
        let u = slow_url.clone();
        tokio::spawn(async move { c.get(u).send().await.unwrap() })
    };
    let s2 = {
        let c = client.clone();
        let u = slow_url.clone();
        tokio::spawn(async move { c.get(u).send().await.unwrap() })
    };
    up_a.wait_arrived(2).await;

    // 保留同一 instance_id 将 B 加入快照（A 的在途计数保留为 >=2，B 为 0）
    mock_reg
        .control()
        .set_service_instances("lc-svc", vec![inst_a, inst_b]);
    mesh.rt.mesh.discovery.refresh().await.unwrap();

    // 连续发 4 个新请求：全部路由至在途为 0 的 B
    for _ in 0..4 {
        let resp = client
            .get(format!("{}/proxy/lc-svc/fast", mesh.inbound_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.json::<Value>().await.unwrap()["tag"],
            "B",
            "A 挂起 2 个慢请求时，least_connections 应全部选中 B"
        );
    }
    assert_eq!(up_a.request_count(), 2);
    assert_eq!(up_b.control().request_count(), 4);

    // 释放 A 的慢请求并等待两者结束
    up_a.release();
    let r1 = s1.await.unwrap();
    let r2 = s2.await.unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r2.status(), StatusCode::OK);
    let _ = r1.bytes().await.unwrap();
    let _ = r2.bytes().await.unwrap();
    // 短暂让出调度确保服务端响应流 InflightGuard 完成 Drop
    tokio::time::sleep(Duration::from_millis(30)).await;

    // 恢复后连续发 6 个新请求，A 与 B 均应恢复获得流量（均衡分配）
    let mut after_a = 0usize;
    let mut after_b = 0usize;
    for _ in 0..6 {
        let resp = client
            .get(format!("{}/proxy/lc-svc/balanced", mesh.inbound_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        match resp.json::<Value>().await.unwrap()["tag"].as_str().unwrap() {
            "A" => after_a += 1,
            "B" => after_b += 1,
            other => panic!("意外 tag：{other}"),
        }
    }
    assert_eq!(after_a + after_b, 6);
    assert!(
        after_a >= 2 && after_b >= 2,
        "释放 A 慢请求后应恢复均衡分配，实际 A={after_a}, B={after_b}"
    );
}

// ============================================================================
// 10. TC-5.2：weighted_round_robin 平滑权重分发（Registry metadata + set_instance_weights）
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc5_2_weighted_round_robin_smooth_distribution() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let up_a = MockUpstreamServer::start("A").await;
    let up_b = MockUpstreamServer::start("B").await;

    let mut inst_a = MockInstance::healthy("wrr-svc", up_a.address(), up_a.port());
    inst_a
        .metadata
        .insert("weight".to_string(), "3".to_string());
    let mut inst_b = MockInstance::healthy("wrr-svc", up_b.address(), up_b.port());
    inst_b
        .metadata
        .insert("weight".to_string(), "1".to_string());
    let uuid_a = Uuid::parse_str(&inst_a.id).unwrap();
    let uuid_b = Uuid::parse_str(&inst_b.id).unwrap();

    mock_reg
        .control()
        .set_service_instances("wrr-svc", vec![inst_a, inst_b]);

    let protection = Arc::new(ProtectionManager::new(
        ProtectionConfig::default(),
        LoadBalancerStrategy::WeightedRoundRobin,
    ));
    let mesh = spawn_protection_mesh(
        mock_reg.base_url(),
        protection,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .await;
    let client = http_client();

    // ① 验证经 MockRegistryServer metadata.weight="3" / "1" 刷新下发：8 次请求 A=6, B=2 且平滑穿插
    let mut seq1 = Vec::with_capacity(8);
    for _ in 0..8 {
        let resp: Value = client
            .get(format!("{}/proxy/wrr-svc/ping", mesh.inbound_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        seq1.push(resp["tag"].as_str().unwrap().to_string());
    }
    let a_count = seq1.iter().filter(|t| t.as_str() == "A").count();
    let b_count = seq1.iter().filter(|t| t.as_str() == "B").count();
    assert_eq!(
        (a_count, b_count),
        (6, 2),
        "权重 3:1 下 8 次应命中 A=6, B=2"
    );
    assert!(
        !seq1.windows(6).any(|w| w.iter().all(|t| t == "A")),
        "Smooth WRR 不得连续 6 次全部打到 A，实际序列：{seq1:?}"
    );

    // ② 验证通过 discovery.set_instance_weights 直接调整权重为 A=1, B=3 后同样平滑分发
    mesh.rt
        .mesh
        .discovery
        .set_instance_weights(HashMap::from([(uuid_a, 1), (uuid_b, 3)]));

    let mut seq2 = Vec::with_capacity(8);
    for _ in 0..8 {
        let resp: Value = client
            .get(format!("{}/proxy/wrr-svc/ping", mesh.inbound_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        seq2.push(resp["tag"].as_str().unwrap().to_string());
    }
    let a_count2 = seq2.iter().filter(|t| t.as_str() == "A").count();
    let b_count2 = seq2.iter().filter(|t| t.as_str() == "B").count();
    assert_eq!(
        (a_count2, b_count2),
        (2, 6),
        "切换权重为 1:3 后 8 次应命中 A=2, B=6"
    );
    assert!(
        !seq2.windows(6).any(|w| w.iter().all(|t| t == "B")),
        "Smooth WRR 不得连续 6 次全部打到 B，实际序列：{seq2:?}"
    );
}

// ============================================================================
// 11. TC-8.1 / TC-8.2 / TC-8.3：管理面保护态势、人工复位与 001 探测正交
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc8_1_and_8_2_and_8_3_admin_protection_reset_and_probe_orthogonality() {
    init_test_tracing();
    let mock_reg = MockRegistryServer::start().await;
    let upstream = MockUpstreamServer::start("OBS").await;
    upstream.control().set_response_override(Some((
        StatusCode::BAD_GATEWAY,
        "text/plain".to_string(),
        "upstream down".to_string(),
    )));

    let inst = MockInstance::healthy("obs-svc", upstream.address(), upstream.port());
    let inst_id = inst.id.clone();
    mock_reg
        .control()
        .set_service_instances("obs-svc", vec![inst]);

    let mut cfg = ProtectionConfig::default();
    cfg.services.insert(
        "obs-svc".to_string(),
        ServiceProtectionOverride {
            rate_limit: Some(RateLimitOverride {
                enabled: Some(true),
                qps: Some(5),
                burst: Some(5),
                max_concurrent: Some(0),
            }),
            circuit_breaker: Some(CircuitBreakerOverride {
                enabled: Some(true),
                window_secs: Some(30),
                min_requests: Some(4),
                failure_rate_threshold: Some(0.5),
                open_duration_secs: Some(30),
                half_open_max_probes: Some(2),
            }),
            outlier_detection: Some(OutlierDetectionOverride {
                enabled: Some(true),
                consecutive_failures: Some(2),
                base_ejection_secs: Some(30),
                max_ejection_secs: Some(300),
                max_ejection_percent: Some(50),
            }),
            retry: Some(RetryOverride {
                enabled: Some(true),
                max_retries: Some(1),
                ..RetryOverride::default()
            }),
            ..ServiceProtectionOverride::default()
        },
    );

    let mock_clock = Arc::new(MockClock::new());
    let clock_dyn: Arc<dyn Clock> = mock_clock.clone();
    let protection = Arc::new(ProtectionManager::with_clock(
        cfg,
        LoadBalancerStrategy::RoundRobin,
        clock_dyn,
    ));
    let mesh = spawn_protection_mesh(
        mock_reg.base_url(),
        protection,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .await;
    let client = http_client();

    // 4 次 502 触发熔断 Open 与异常实例摘除
    for _ in 0..4 {
        let resp = client
            .get(format!("{}/proxy/obs-svc/ping", mesh.inbound_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    }
    // 第 5 次消耗最后 1 个限流令牌并命中熔断 Open → 503 circuit_open
    let cb_rej = client
        .get(format!("{}/proxy/obs-svc/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(cb_rej.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        cb_rej.json::<Value>().await.unwrap()["code"],
        "circuit_open"
    );
    // 第 6 次限流令牌耗尽 → 429 rate_limited
    let rl_rej = client
        .get(format!("{}/proxy/obs-svc/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(rl_rej.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        rl_rej.json::<Value>().await.unwrap()["code"],
        "rate_limited"
    );
    assert_eq!(upstream.control().request_count(), 4);

    // TC-8.1：校验 GET /api/v1/mesh/protection 完整 snake_case 字段
    let snapshot: Value = client
        .get(format!("{}/api/v1/mesh/protection", mesh.admin_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["default_lb_strategy"], "round_robin");
    let svc_view = snapshot["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["service"] == "obs-svc")
        .expect("应包含 obs-svc 保护视图");
    assert_eq!(svc_view["lb_strategy"], "round_robin");
    assert_eq!(svc_view["circuit_breaker"]["enabled"], true);
    assert_eq!(svc_view["circuit_breaker"]["state"], "open");
    assert_eq!(svc_view["circuit_breaker"]["window_requests"], 4);
    assert_eq!(svc_view["circuit_breaker"]["window_failures"], 4);
    assert!(
        (svc_view["circuit_breaker"]["failure_rate"]
            .as_f64()
            .unwrap()
            - 1.0)
            .abs()
            < f64::EPSILON
    );
    assert!(
        svc_view["circuit_breaker"]["open_remaining_secs"]
            .as_u64()
            .unwrap()
            >= 1
    );
    assert_eq!(svc_view["circuit_breaker"]["rejected_total"], 1);
    assert_eq!(svc_view["rate_limit"]["enabled"], true);
    assert_eq!(svc_view["rate_limit"]["qps"], 5);
    assert_eq!(svc_view["rate_limit"]["burst"], 5);
    assert_eq!(svc_view["rate_limit"]["max_concurrent"], 0);
    assert_eq!(svc_view["rate_limit"]["inflight"], 0);
    assert_eq!(svc_view["rate_limit"]["rejected_total"], 1);
    assert_eq!(svc_view["retry"]["enabled"], true);
    assert_eq!(svc_view["retry"]["retries_total"], 0);
    assert_eq!(svc_view["retry"]["budget_exhausted_total"], 0);
    let ejected = svc_view["ejected_instances"].as_array().unwrap();
    assert_eq!(ejected.len(), 1);
    assert_eq!(ejected[0]["instance_id"], inst_id);
    assert!(ejected[0]["ejection_count"].as_u64().unwrap() >= 1);
    assert!(ejected[0]["remaining_secs"].as_u64().unwrap() >= 1);

    // TC-8.3：熔断 Open + 限流耗尽双满态下，001 探测完全正交（200 ok、上游零请求、保护拒绝计数不增）
    let probe_resp = client
        .get(format!("{}/proxy/obs-svc/ping", mesh.inbound_url))
        .header("x-velox-trace-probe", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(probe_resp.status(), StatusCode::OK);
    let probe_json: Value = probe_resp.json().await.unwrap();
    assert_eq!(probe_json["result"], "ok");
    assert_eq!(probe_json["steps"].as_array().unwrap().len(), 4);
    assert_eq!(
        upstream.control().request_count(),
        4,
        "探测请求不得增加上游计数"
    );
    let after_probe = fetch_service_protection(&client, &mesh.admin_url, "obs-svc").await;
    assert_eq!(after_probe["circuit_breaker"]["state"], "open");
    assert_eq!(after_probe["circuit_breaker"]["rejected_total"], 1);
    assert_eq!(after_probe["rate_limit"]["rejected_total"], 1);

    // TC-8.2：人工复位 obs-svc（熔断回 Closed + 清空摘除），恢复上游并补充令牌后立即返 200
    let reset_resp = client
        .post(format!(
            "{}/api/v1/mesh/protection/obs-svc/reset",
            mesh.admin_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(reset_resp.status(), StatusCode::OK);
    let reset_json: Value = reset_resp.json().await.unwrap();
    assert_eq!(reset_json["service"], "obs-svc");
    assert_eq!(reset_json["existed"], true);
    assert_eq!(reset_json["circuit_reset"], true);
    assert_eq!(reset_json["cleared_ejected_instances"], 1);

    upstream.control().set_response_override(None);
    mock_clock.advance(Duration::from_secs(1));

    let recovered = client
        .get(format!("{}/proxy/obs-svc/ping", mesh.inbound_url))
        .send()
        .await
        .unwrap();
    assert_eq!(recovered.status(), StatusCode::OK);
    assert_eq!(recovered.json::<Value>().await.unwrap()["tag"], "OBS");

    let after_reset = fetch_service_protection(&client, &mesh.admin_url, "obs-svc").await;
    assert_eq!(after_reset["circuit_breaker"]["state"], "closed");
    assert!(after_reset["ejected_instances"]
        .as_array()
        .unwrap()
        .is_empty());

    // 未知服务调 reset 幂等返回 existed=false
    let unknown_reset = client
        .post(format!(
            "{}/api/v1/mesh/protection/unknown-svc/reset",
            mesh.admin_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_reset.status(), StatusCode::OK);
    let unknown_json: Value = unknown_reset.json().await.unwrap();
    assert_eq!(unknown_json["service"], "unknown-svc");
    assert_eq!(unknown_json["existed"], false);
    assert_eq!(unknown_json["circuit_reset"], false);
    assert_eq!(unknown_json["cleared_ejected_instances"], 0);
}
