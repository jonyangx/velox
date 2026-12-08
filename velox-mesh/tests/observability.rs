//! velox-mesh 可观测性隔离 E2E 测试套件（006-observability-metrics-trace）。
//!
//! 覆盖：
//! - TC-2.1：管理面 `:8101/metrics` Prometheus 0.0.4 指标导出（RED + 保护层动态指标 + watch 状态）
//!   与数据面 `:8100/metrics` 返回 404 隔离红线；
//! - TC-2.2：W3C `traceparent` / `x-request-id` 校验、子级 span 透传、响应头回写、
//!   内存日志 `trace_id` 关联以及 `001-trace-stainings` 探测模式零上游兼容。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use reqwest::Client;
use serde_json::Value;
use tokio::sync::watch;
use tower::ServiceExt;

use velox_common::metrics::PROMETHEUS_CONTENT_TYPE;
use velox_common::test_support::mocks::{MockInstance, MockRegistryServer, MockUpstreamServer};
use velox_common::test_support::{capture_logs_async, init_test_tracing};
use velox_common::trace::{parse_traceparent, REQUEST_ID_HEADER, TRACEPARENT_HEADER};
use velox_mesh::api;
use velox_mesh::config::{
    CircuitBreakerOverride, LoadBalancerStrategy, OutlierDetectionOverride, PluginsConfig,
    ProtectionConfig, RateLimitOverride, RetryOverride, ServiceProtectionOverride,
};
use velox_mesh::discovery::Discovery;
use velox_mesh::protection::{MockClock, ProtectionManager};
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

/// 在进程内本地回环（`127.0.0.1:0`）装配完整 `velox-mesh` 数据面与管理面。
async fn spawn_observability_mesh(
    registry_endpoint: &str,
    protection: Arc<ProtectionManager>,
) -> InProcessMesh {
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
    let rt = MeshRuntime::assemble_with_protection(
        state,
        &PluginsConfig::default(),
        protection,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .expect("MeshRuntime::assemble_with_protection 失败");

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    rt.plugins.attach_shutdown(shutdown_rx.clone());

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
        .expect("构建测试 reqwest 客户端失败")
}

/// TC-2.1：验证数据面 `:8100/metrics` 返回 404，管理面 `:8101/metrics` 返回合法 Prometheus 0.0.4，
/// 包含 RED 指标、在途计数、熔断状态、限流拒绝、重试次数、异常摘除实例数与 watch 状态。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc2_1_mesh_admin_metrics_and_inbound_404() {
    init_test_tracing();

    let registry = MockRegistryServer::start().await;
    let up_a = MockUpstreamServer::start("obs-a").await;
    let up_b = MockUpstreamServer::start("obs-b").await;
    registry.control().set_service_instances(
        "obs-svc",
        vec![
            MockInstance::healthy("obs-svc", up_a.address(), up_a.port()),
            MockInstance::healthy("obs-svc", up_b.address(), up_b.port()),
        ],
    );

    let clock = Arc::new(MockClock::new());
    let mut services = BTreeMap::new();
    services.insert(
        "obs-svc".to_string(),
        ServiceProtectionOverride {
            load_balancer_strategy: Some(LoadBalancerStrategy::RoundRobin),
            rate_limit: Some(RateLimitOverride {
                enabled: Some(true),
                qps: Some(1),
                burst: Some(5),
                max_concurrent: Some(0),
            }),
            circuit_breaker: Some(CircuitBreakerOverride {
                enabled: Some(true),
                window_secs: Some(10),
                min_requests: Some(2),
                failure_rate_threshold: Some(0.5),
                open_duration_secs: Some(30),
                half_open_max_probes: Some(1),
            }),
            outlier_detection: Some(OutlierDetectionOverride {
                enabled: Some(true),
                consecutive_failures: Some(1),
                base_ejection_secs: Some(30),
                max_ejection_secs: Some(60),
                max_ejection_percent: Some(50),
            }),
            retry: Some(RetryOverride {
                enabled: Some(true),
                max_retries: Some(1),
                retryable_methods: Some(vec!["GET".to_string()]),
                retryable_statuses: Some(vec![502, 503, 504]),
                budget_ratio: Some(1.0),
                budget_min_concurrency: Some(10),
            }),
        },
    );
    let protection = Arc::new(ProtectionManager::with_clock(
        ProtectionConfig {
            default: Default::default(),
            services,
        },
        LoadBalancerStrategy::RoundRobin,
        clock,
    ));

    let mesh = spawn_observability_mesh(registry.base_url(), protection).await;
    let client = http_client();

    // 1. 数据面严禁暴露 /metrics（应返回 404）
    let inbound_metrics = client
        .get(format!("{}/metrics", mesh.inbound_url))
        .send()
        .await
        .expect("请求数据面 /metrics 失败");
    assert_eq!(
        inbound_metrics.status(),
        StatusCode::NOT_FOUND,
        "数据面 /metrics 必须返回 404"
    );

    // 2. 正常代理请求（消耗令牌 1/5）
    let r1 = client
        .get(format!("{}/proxy/obs-svc/v1/ok", mesh.inbound_url))
        .send()
        .await
        .expect("请求 1 失败");
    assert_eq!(r1.status(), StatusCode::OK);

    // 3. 触发 502 → 异常摘除 + 重试到健康实例成功（消耗令牌 2/5）
    let bad_gateway = Some((
        StatusCode::BAD_GATEWAY,
        "text/plain".to_string(),
        "bad gateway".to_string(),
    ));
    if up_a.control().request_count() == 1 {
        up_b.control().set_response_override(bad_gateway);
    } else {
        up_a.control().set_response_override(bad_gateway);
    }
    let r2 = client
        .get(format!("{}/proxy/obs-svc/v1/retry", mesh.inbound_url))
        .send()
        .await
        .expect("请求 2 失败");
    assert_eq!(
        r2.status(),
        StatusCode::OK,
        "502 应自动重试至健康实例返回 200"
    );

    // 4. 双实例切 500（不触发重试与摘除）连发两次使熔断窗口失败率达到 2/4 = 0.5 → 熔断 Open（令牌 3/5、4/5）
    up_a.control().set_response_override(None);
    up_b.control().set_response_override(None);
    up_a.control().set_fail_500(true);
    up_b.control().set_fail_500(true);

    let r3 = client
        .get(format!("{}/proxy/obs-svc/v1/fail1", mesh.inbound_url))
        .send()
        .await
        .expect("请求 3 失败");
    assert_eq!(r3.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let r4 = client
        .get(format!("{}/proxy/obs-svc/v1/fail2", mesh.inbound_url))
        .send()
        .await
        .expect("请求 4 失败");
    assert_eq!(r4.status(), StatusCode::INTERNAL_SERVER_ERROR);

    // 5. 熔断器已 Open，下一次请求直接返回 503 circuit_open（消耗令牌 5/5）
    let r5 = client
        .get(format!("{}/proxy/obs-svc/v1/open", mesh.inbound_url))
        .send()
        .await
        .expect("请求 5 失败");
    assert_eq!(r5.status(), StatusCode::SERVICE_UNAVAILABLE);
    let r5_body: Value = r5.json().await.expect("解析 503 JSON 失败");
    assert_eq!(r5_body["code"], "circuit_open");

    // 6. 令牌桶已空且 MockClock 冻结，下一次请求被限流拦截返回 429 rate_limited
    let r6 = client
        .get(format!("{}/proxy/obs-svc/v1/limited", mesh.inbound_url))
        .send()
        .await
        .expect("请求 6 失败");
    assert_eq!(r6.status(), StatusCode::TOO_MANY_REQUESTS);
    let r6_body: Value = r6.json().await.expect("解析 429 JSON 失败");
    assert_eq!(r6_body["code"], "rate_limited");

    // 7. 抓取管理面 GET :8101/metrics 并断言 Prometheus 0.0.4 响应与全部关键指标
    let metrics_resp = client
        .get(format!("{}/metrics", mesh.admin_url))
        .send()
        .await
        .expect("抓取管理面 /metrics 失败");
    assert_eq!(metrics_resp.status(), StatusCode::OK);
    let content_type = metrics_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        content_type.contains("text/plain; version=0.0.4"),
        "Content-Type 应符合 Prometheus 0.0.4（期望含 text/plain; version=0.0.4，实际 {content_type:?}）"
    );
    assert_eq!(content_type, PROMETHEUS_CONTENT_TYPE);

    let text = metrics_resp.text().await.expect("读取 /metrics 响应体失败");
    for expected in [
        "velox_mesh_requests_total",
        r#"velox_mesh_requests_total{service="obs-svc",protocol="h1",status_class="2xx"} 2"#,
        r#"velox_mesh_requests_total{service="obs-svc",protocol="h1",status_class="5xx"} 2"#,
        r#"velox_mesh_requests_total{service="obs-svc",protocol="protection",status_class="5xx"} 1"#,
        r#"velox_mesh_requests_total{service="obs-svc",protocol="protection",status_class="4xx"} 1"#,
        "velox_mesh_request_duration_seconds_bucket",
        r#"velox_mesh_inflight_requests{service="obs-svc"} 0"#,
        r#"velox_mesh_circuit_state{service="obs-svc"} 1"#,
        r#"velox_mesh_rate_limited_total{service="obs-svc"} 1"#,
        r#"velox_mesh_retries_total{service="obs-svc"} 1"#,
        r#"velox_mesh_outlier_ejected_instances{service="obs-svc"} 1"#,
        "velox_mesh_registry_watch_state",
    ] {
        assert!(
            text.contains(expected),
            "管理面 /metrics 缺少预期片段 {expected:?}，完整输出：\n{text}"
        );
    }
}

/// TC-2.2：验证 W3C `traceparent` / `x-request-id` 下游子 span 透传、响应头回写、
/// 内存日志 `trace_id` 捕获、缺失/非法头自动重生以及 `X-Velox-Trace-Probe: 1` 零上游兼容。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc2_2_mesh_traceparent_propagation_logging_and_probe_compat() {
    init_test_tracing();

    let registry = MockRegistryServer::start().await;
    let upstream = MockUpstreamServer::start("trace-up").await;
    registry.control().set_service_instances(
        "trace-svc",
        vec![MockInstance::healthy(
            "trace-svc",
            upstream.address(),
            upstream.port(),
        )],
    );

    let mesh = spawn_observability_mesh(
        registry.base_url(),
        Arc::new(ProtectionManager::disabled_default()),
    )
    .await;
    let client = http_client();

    // 1. 入站携带合法 traceparent + x-request-id
    let incoming_tid = "4bf92f3577b34da6a3ce929d0e0e4736";
    let incoming_parent = "00f067aa0ba902b7";
    let incoming_tp = format!("00-{incoming_tid}-{incoming_parent}-01");
    let incoming_rid = "req-mesh-01";

    let resp = client
        .get(format!("{}/proxy/trace-svc/api/v1/echo", mesh.inbound_url))
        .header(TRACEPARENT_HEADER, &incoming_tp)
        .header(REQUEST_ID_HEADER, incoming_rid)
        .send()
        .await
        .expect("带 traceparent 请求失败");
    assert_eq!(resp.status(), StatusCode::OK);

    let resp_tp = resp
        .headers()
        .get(TRACEPARENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("响应缺少 traceparent 头");
    let resp_rid = resp
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("响应缺少 x-request-id 头");
    let (resp_tid, resp_span, resp_flags) =
        parse_traceparent(resp_tp).expect("响应 traceparent 格式应合法");
    assert_eq!(resp_tid, incoming_tid);
    assert_ne!(resp_span, incoming_parent);
    assert_eq!(resp_flags, 0x01);
    assert_eq!(resp_rid, incoming_rid);

    let recorded = upstream.control().recorded_requests();
    assert_eq!(recorded.len(), 1);
    let up_tp = recorded[0]
        .headers
        .get(TRACEPARENT_HEADER)
        .expect("上游未收到 traceparent 头");
    let up_rid = recorded[0]
        .headers
        .get(REQUEST_ID_HEADER)
        .expect("上游未收到 x-request-id 头");
    let (up_tid, up_parent, up_flags) =
        parse_traceparent(up_tp).expect("上游收到的 traceparent 格式应合法");
    assert_eq!(up_tid, incoming_tid, "上游 trace_id 必须与入站一致");
    assert_ne!(
        up_parent, incoming_parent,
        "上游 parent_id 必须换新 span_id"
    );
    assert_ne!(
        up_parent, resp_span,
        "下游子 span_id 应独立于当前请求 span_id"
    );
    assert_eq!(up_flags, 0x01);
    assert_eq!(up_rid, incoming_rid);

    // 2. 在 capture_logs_async 下经进程内 Router 发起请求并断言内存日志捕获到 trace_id
    let router = api::plugin_inbound_router(Arc::clone(&mesh.rt));
    let incoming_tp_for_log = incoming_tp.clone();
    let (log_status, log_lines) = capture_logs_async(async move {
        let req = axum::http::Request::builder()
            .uri("/proxy/missing-svc/v1/log-check")
            .header(TRACEPARENT_HEADER, &incoming_tp_for_log)
            .header(REQUEST_ID_HEADER, incoming_rid)
            .body(axum::body::Body::empty())
            .unwrap();
        router.oneshot(req).await.unwrap().status()
    })
    .await;
    assert_eq!(log_status, StatusCode::NOT_FOUND);
    assert!(
        log_lines.iter().any(|line| line.contains(incoming_tid)),
        "内存日志应捕获到 trace_id={incoming_tid}，实际日志：\n{log_lines:?}"
    );

    // 3. 入站缺失或非法 traceparent → 自动生成合法 32-hex trace_id 透传上游并回写响应头
    let resp_missing = client
        .get(format!(
            "{}/proxy/trace-svc/api/v1/auto-gen",
            mesh.inbound_url
        ))
        .send()
        .await
        .expect("缺失 traceparent 请求失败");
    assert_eq!(resp_missing.status(), StatusCode::OK);
    let gen_resp_tp = resp_missing
        .headers()
        .get(TRACEPARENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("缺失入站头时响应仍应回写 traceparent");
    let gen_resp_rid = resp_missing
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("缺失入站头时响应仍应回写 x-request-id");
    let (gen_tid, _, _) = parse_traceparent(gen_resp_tp).expect("自动生成的 traceparent 应合法");
    assert_eq!(gen_tid.len(), 32);
    assert_eq!(gen_resp_rid, gen_tid);

    let recorded = upstream.control().recorded_requests();
    assert_eq!(recorded.len(), 2);
    let up_gen_tp = recorded[1]
        .headers
        .get(TRACEPARENT_HEADER)
        .expect("上游应收到自动生成的 traceparent");
    let (up_gen_tid, _, _) = parse_traceparent(up_gen_tp).expect("上游自动生成 traceparent 应合法");
    assert_eq!(up_gen_tid, gen_tid);
    assert_eq!(
        recorded[1]
            .headers
            .get(REQUEST_ID_HEADER)
            .map(String::as_str),
        Some(gen_tid.as_str())
    );

    let resp_invalid = client
        .get(format!(
            "{}/proxy/trace-svc/api/v1/bad-tp",
            mesh.inbound_url
        ))
        .header(
            TRACEPARENT_HEADER,
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
        )
        .send()
        .await
        .expect("非法 traceparent 请求失败");
    assert_eq!(resp_invalid.status(), StatusCode::OK);
    let inv_resp_tp = resp_invalid
        .headers()
        .get(TRACEPARENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("非法入站头时响应仍应回写重生后的 traceparent");
    let (inv_tid, _, _) = parse_traceparent(inv_resp_tp).expect("重生后的 traceparent 应合法");
    assert_ne!(inv_tid, "00000000000000000000000000000000");

    let recorded = upstream.control().recorded_requests();
    assert_eq!(recorded.len(), 3);
    let up_inv_tp = recorded[2]
        .headers
        .get(TRACEPARENT_HEADER)
        .expect("上游应收到重生后的 traceparent");
    let (up_inv_tid, _, _) = parse_traceparent(up_inv_tp).expect("上游重生 traceparent 应合法");
    assert_eq!(up_inv_tid, inv_tid);

    // 4. 001-trace-stainings 兼容：X-Velox-Trace-Probe: 1 仍返回 200 JSON 报告、上游零新增请求且回写追踪头
    let upstream_before_probe = upstream.control().request_count();
    let probe_resp = client
        .get(format!(
            "{}/proxy/trace-svc/api/v1/probe-check",
            mesh.inbound_url
        ))
        .header("x-velox-trace-probe", "1")
        .header(TRACEPARENT_HEADER, &incoming_tp)
        .header(REQUEST_ID_HEADER, "req-probe-01")
        .send()
        .await
        .expect("探测请求失败");
    assert_eq!(probe_resp.status(), StatusCode::OK);

    let probe_resp_tp = probe_resp
        .headers()
        .get(TRACEPARENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("探测响应应回写 traceparent");
    let probe_resp_rid = probe_resp
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .expect("探测响应应回写 x-request-id");
    let (probe_tid, _, _) = parse_traceparent(probe_resp_tp).expect("探测响应 traceparent 应合法");
    assert_eq!(probe_tid, incoming_tid);
    assert_eq!(probe_resp_rid, "req-probe-01");

    let report: Value = probe_resp.json().await.expect("解析探测 JSON 报告失败");
    assert_eq!(report["result"], "ok");
    assert_eq!(
        report["steps"].as_array().map(Vec::len),
        Some(4),
        "探测成功报告应含 4 步：{report}"
    );
    assert_eq!(
        upstream.control().request_count(),
        upstream_before_probe,
        "探测请求不得向上游发送任何流量"
    );
}
