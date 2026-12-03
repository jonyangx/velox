//! 探测模式集成测试（02-architecture §6.2 用例组：AC-1/5/6/7/8 + E-6/E-8）。
//!
//! 「上游零请求」的权威断言在本套件（假上游计数器，进程内可靠计数）；
//! 日志文件断言不进集成测试（避免 velox_common init 副作用），由单测 scoped
//! 捕获 + e2e 真实文件双层承担（02-architecture §6.2）。

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tower::ServiceExt; // oneshot
use velox_mesh::api::inbound_router;
use velox_mesh::discovery::Endpoint;
use velox_mesh::proxy::PROBE_LOG_KEYWORD;

use common::{
    fake_upstream, get, make_state, make_state_with_age, post, send_body, send_json,
    state_with_instances, with_header, with_probe,
};

/// AC-1：探测主链路——200 + 完整报告（probe_id/result/四步/request），假上游计数恒 0。
#[tokio::test]
async fn probe_report_ok_and_upstream_receives_zero_requests() {
    common::init_test_tracing();
    let (address, port, counter) = fake_upstream("A").await;
    let state = state_with_instances("demo-provider", &[(address.as_str(), port)]);
    let app = inbound_router(state);

    let req = with_probe(get("/proxy/demo-provider/api/v1/greeting/velox?a=1"));
    let (status, value) = send_json(&app, req).await;

    assert_eq!(status, 200, "探测恒 200（Q4）");
    // 冻结最低字段集（FR-3）
    for key in [
        "probe_id",
        "result",
        "snapshot_age_secs",
        "request",
        "steps",
    ] {
        assert!(value.get(key).is_some(), "报告缺少字段 {key}：{value}");
    }
    assert!(
        !value["probe_id"].as_str().unwrap().is_empty(),
        "probe_id 非空"
    );
    assert_eq!(value["result"], "ok");

    // 四步链路（FR-2）：路由匹配 / 服务发现 / 负载均衡 / 目标 URL
    let steps = value["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 4, "成功探测恒 4 步：{steps:?}");
    assert_eq!(steps[0]["step"], "route_match");
    assert_eq!(steps[0]["service"], "demo-provider");
    assert_eq!(steps[0]["method"], "GET");
    assert_eq!(steps[0]["sub_path"], "/api/v1/greeting/velox");
    assert_eq!(steps[1]["step"], "service_discovery");
    assert_eq!(steps[1]["found"], true);
    assert_eq!(steps[1]["healthy_instances"], 1);
    assert_eq!(steps[2]["step"], "load_balance");
    assert_eq!(steps[2]["strategy"], "round_robin");
    assert_eq!(steps[2]["preview"], true);
    assert_eq!(steps[3]["step"], "target_url");
    // 目标 URL 指向选中实例（base_url + 转发路径 + query）
    let url = steps[3]["url"].as_str().unwrap();
    assert!(
        url.starts_with(&format!("http://{address}:{port}")),
        "目标 URL 应指向选中实例：{url}"
    );
    assert!(
        url.ends_with("/api/v1/greeting/velox?a=1"),
        "目标 URL：{url}"
    );

    // request 信息
    assert_eq!(value["request"]["method"], "GET");
    assert_eq!(
        value["request"]["path"],
        "/proxy/demo-provider/api/v1/greeting/velox"
    );
    assert_eq!(value["request"]["query"], "a=1");

    // 假上游计数恒 0（FR-2 结构性保证：第 5 步不可达）
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "探测不得向上游发送任何请求"
    );
}

/// AC-5：LB 游标不受扰动——穿插 10 次探测后轮询序列与基线延续一致。
#[tokio::test]
async fn probes_do_not_disturb_round_robin_sequence() {
    common::init_test_tracing();
    let (addr_a, port_a, counter_a) = fake_upstream("A").await;
    let (addr_b, port_b, counter_b) = fake_upstream("B").await;
    // ≥2 实例（N-1 前提），按 A、B 顺序入快照
    let state = state_with_instances(
        "svc",
        &[(addr_a.as_str(), port_a), (addr_b.as_str(), port_b)],
    );
    let app = inbound_router(state);

    // ① 基线：交替普通请求 ≥4 次（游标 0 起：A,B,A,B）
    let mut baseline = Vec::new();
    for _ in 0..4 {
        let (_, body) = send_body(&app, get("/proxy/svc/ping")).await;
        baseline.push(body);
    }
    assert_eq!(
        baseline,
        ["\"A\"", "\"B\"", "\"A\"", "\"B\""],
        "轮询基线应确定"
    );

    // ② 穿插执行 10 次探测
    let mut probe_ports = Vec::new();
    for _ in 0..10 {
        let (_, value) = send_json(&app, with_probe(get("/proxy/svc/ping"))).await;
        assert_eq!(value["result"], "ok");
        assert_eq!(value["steps"][2]["preview"], true);
        probe_ports.push(value["steps"][2]["selected"]["port"].as_u64().unwrap());
    }
    assert!(
        probe_ports
            .iter()
            .all(|p| *p == port_a as u64 || *p == port_b as u64),
        "探测预览选中实例应 ∈ {{A,B}}：{probe_ports:?}"
    );

    // ③ 序列与基线延续一致（游标未被探测推进：接着 A,B,A,B）
    let mut after = Vec::new();
    for _ in 0..4 {
        let (_, body) = send_body(&app, get("/proxy/svc/ping")).await;
        after.push(body);
    }
    assert_eq!(
        after,
        ["\"A\"", "\"B\"", "\"A\"", "\"B\""],
        "探测后轮询序列不应错位"
    );

    // ④ 假上游计数仅反映普通请求（探测零到达）
    let total = counter_a.load(Ordering::SeqCst) + counter_b.load(Ordering::SeqCst);
    assert_eq!(total, 8, "上游只应收到 8 个普通请求（探测零到达）");
}

/// AC-6：异常链路两态——no_such_service / no_healthy_instance，均 200 且终止于服务发现步。
#[tokio::test]
async fn probe_two_absence_states_terminate_at_discovery_step() {
    common::init_test_tracing();
    // 场景 a：服务名不存在（E-1）
    let app = inbound_router(make_state(BTreeMap::new()));
    let (status, value) = send_json(&app, with_probe(get("/proxy/ghost/ping"))).await;
    assert_eq!(status, 200);
    assert_eq!(value["result"], "no_such_service");
    let steps = value["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2, "异常探测应终止于服务发现步：{steps:?}");
    assert_eq!(steps[1]["step"], "service_discovery");
    assert_eq!(steps[1]["found"], false);

    // 场景 b：服务存在但无健康实例（E-2，全部被 TTL 剔除）
    let services = BTreeMap::from([("ghost".to_string(), Vec::new())]);
    let app = inbound_router(make_state(services));
    let (status, value) = send_json(&app, with_probe(get("/proxy/ghost/ping"))).await;
    assert_eq!(status, 200);
    assert_eq!(value["result"], "no_healthy_instance");
    let steps = value["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[1]["step"], "service_discovery");
    assert_eq!(steps[1]["found"], true);
    assert_eq!(steps[1]["healthy_instances"], 0);
}

/// AC-7/E-3：registry 停机降级——消费旧快照照常探测，`snapshot_age_secs` 非空且 ≥ 注入年龄。
#[tokio::test]
async fn probe_on_stale_snapshot_reports_age() {
    common::init_test_tracing();
    let (address, port, _counter) = fake_upstream("A").await;
    let services = BTreeMap::from([(
        "svc".to_string(),
        vec![Endpoint {
            instance_id: uuid::Uuid::new_v4(),
            address: address.clone(),
            port,
        }],
    )]);
    let state = make_state_with_age(services, Some(Instant::now() - Duration::from_secs(7)));
    let app = inbound_router(state);

    let (status, value) = send_json(&app, with_probe(get("/proxy/svc/ping"))).await;
    assert_eq!(status, 200);
    assert_eq!(value["result"], "ok");
    let age = value["snapshot_age_secs"]
        .as_u64()
        .expect("降级快照应有年龄");
    assert!(age >= 7, "快照年龄应 ≥ 7s，实际 {age}s");
}

/// AC-7/E-4：快照从未成功拉取——按 E-1 语义如实报告、age=null、不 panic。
#[tokio::test]
async fn probe_on_never_fetched_snapshot_is_honest_and_stable() {
    common::init_test_tracing();
    let state = make_state_with_age(BTreeMap::new(), None);
    let app = inbound_router(state);

    let (status, value) = send_json(&app, with_probe(get("/proxy/any/ping"))).await;
    assert_eq!(status, 200);
    assert_eq!(value["result"], "no_such_service");
    assert!(
        value["snapshot_age_secs"].is_null(),
        "从未拉取的快照年龄应为 null"
    );
}

/// E-6/E-8/NFR-4：method 覆盖、body 不转发、hop-by-hop 过滤、敏感头只记名不记值、query 原样。
#[tokio::test]
async fn probe_records_methods_and_header_names_only() {
    common::init_test_tracing();
    let (address, port, counter) = fake_upstream("A").await;
    let state = state_with_instances("svc", &[(address.as_str(), port)]);
    let app = inbound_router(state);

    // ① POST 探测：method 记录正确、body 不转发（计数恒 0）
    let req = with_probe(post("/proxy/svc/upload", "payload-bytes"));
    let (status, value) = send_json(&app, req).await;
    assert_eq!(status, 200);
    assert_eq!(value["result"], "ok");
    assert_eq!(value["request"]["method"], "POST");
    assert_eq!(value["request"]["path"], "/proxy/svc/upload");
    assert_eq!(counter.load(Ordering::SeqCst), 0, "body 不转发，上游零请求");

    // ② hop-by-hop 头不入转发名单；敏感头只记名不记值；query 原样呈现
    let req = with_header(get("/proxy/svc/ping?token=abc"), "connection", "close");
    let req = with_header(req, "authorization", "Bearer top-secret");
    let req = with_probe(req);
    let req = common::with_header(req, "cookie", "session=private");
    let (_, value) = send_json(&app, req).await;
    let names: Vec<&str> = value["request"]["forwarded_header_names"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(
        !names.contains(&"connection"),
        "hop-by-hop 头不应入名单：{names:?}"
    );
    assert!(names.contains(&"authorization"), "敏感头应记名：{names:?}");
    assert!(names.contains(&"cookie"), "敏感头应记名：{names:?}");
    // 值不得出现在任何序列化输出（对报告 JSON 全文断言）
    let raw = serde_json::to_string(&value).unwrap();
    for secret in ["top-secret", "private", "Bearer"] {
        assert!(!raw.contains(secret), "头值 '{secret}' 泄漏进报告：{raw}");
    }
    assert_eq!(
        value["request"]["query"], "token=abc",
        "query 原样呈现（Q8）"
    );
}

/// AC-8/NFR-1：单次探测 mesh 处理耗时 P99 ≤ 5 ms（进程内 oneshot，样本 ≥100）。
#[tokio::test]
async fn probe_latency_p99_within_budget() {
    common::init_test_tracing();
    // 探测不做连通性检查（OP-7）：实例地址可不路由，仅验证 mesh 处理耗时
    let state = state_with_instances("svc", &[("10.0.0.1", 9000)]);
    let app = inbound_router(state);

    let mut samples = Vec::new();
    for _ in 0..120 {
        let start = Instant::now();
        let res = app
            .clone()
            .oneshot(with_probe(get("/proxy/svc/ping")))
            .await
            .unwrap();
        let _ = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        samples.push(start.elapsed());
    }
    let p99 = p99_of(&samples);
    assert!(
        p99 <= Duration::from_millis(5),
        "探测 P99 应 ≤ 5ms，实测 {p99:?}"
    );
}

/// AC-8/NFR-1：混跑退化——探测+普通交替的正常转发 P99 相对基线退化 ≤ 10%
/// （02-architecture §6.4 降噪口径：基线与混跑各 3 轮取中位 P99；测量前先预热）。
#[tokio::test]
async fn mixed_probe_traffic_degrades_normal_forwarding_within_budget() {
    common::init_test_tracing();
    let (address, port, _counter) = fake_upstream("A").await;
    let state = state_with_instances("svc", &[(address.as_str(), port)]);
    let app = inbound_router(state);

    // 预热：连接池/路由表就绪后再计时
    for _ in 0..20 {
        let _ = send_body(&app, get("/proxy/svc/ping")).await;
    }

    // §6.4 降噪口径：基线与混跑各 5 轮、每轮 200 样本取 P99，再取中位比较；
    // 轮序交替（基线先/混跑先）以抵消宿主负载单向漂移。样本只取普通请求耗时
    // （退化对象 = 正常转发 P99），混跑中穿插的探测请求不计时。
    let n = 200;
    let rounds = 5;
    let mut baseline_p99s = Vec::new();
    let mut mixed_p99s = Vec::new();
    for round in 0..rounds {
        let baseline_first = round % 2 == 0;

        let mut baseline_samples = Vec::with_capacity(n);
        let mut mixed_samples = Vec::with_capacity(n);
        // 轮序交替：偶数轮先测基线，奇数轮先测混跑
        let baseline_block = async {
            for _ in 0..n {
                let start = Instant::now();
                let res = app.clone().oneshot(get("/proxy/svc/ping")).await.unwrap();
                let _ = axum::body::to_bytes(res.into_body(), usize::MAX)
                    .await
                    .unwrap();
                baseline_samples.push(start.elapsed());
            }
        };
        let mixed_block = async {
            for _ in 0..n {
                let _ = app
                    .clone()
                    .oneshot(with_probe(get("/proxy/svc/ping")))
                    .await
                    .unwrap();
                let start = Instant::now();
                let res = app.clone().oneshot(get("/proxy/svc/ping")).await.unwrap();
                let _ = axum::body::to_bytes(res.into_body(), usize::MAX)
                    .await
                    .unwrap();
                mixed_samples.push(start.elapsed());
            }
        };
        if baseline_first {
            baseline_block.await;
            mixed_block.await;
        } else {
            mixed_block.await;
            baseline_block.await;
        }
        baseline_p99s.push(p99_of(&baseline_samples));
        mixed_p99s.push(p99_of(&mixed_samples));
    }
    baseline_p99s.sort();
    mixed_p99s.sort();
    let baseline = baseline_p99s[baseline_p99s.len() / 2]; // 5 轮中位
    let mixed = mixed_p99s[mixed_p99s.len() / 2];
    assert!(
        mixed.as_micros() * 10 <= baseline.as_micros() * 11,
        "混跑正常转发 P99（{mixed:?}）相对基线（{baseline:?}）退化应 ≤ 10%"
    );
}

/// AC-2 响应面补充：全 router 链路下染色事件可还原（≥4 条、同 probe_id、五事件序）。
/// 权威自动化在 probe.rs 单测（scoped 捕获）；此处覆盖 router 装配路径的日志发射。
#[tokio::test]
async fn probe_through_router_emits_dyed_events_in_order() {
    common::init_test_tracing();
    let (address, port, counter) = fake_upstream("A").await;
    let state = state_with_instances("svc", &[(address.as_str(), port)]);
    let app = inbound_router(state);

    let (report, lines) = common::capture_logs_async(async {
        let (_, value) = send_json(&app, with_probe(get("/proxy/svc/ping"))).await;
        value
    })
    .await;

    let probe_id = report["probe_id"].as_str().unwrap().to_string();
    let dyed: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains(PROBE_LOG_KEYWORD))
        .collect();
    assert!(
        dyed.len() >= 4,
        "应发射 ≥4 条染色事件，实际 {}：{dyed:#?}",
        dyed.len()
    );
    assert!(
        dyed.iter().all(|line| line.contains(&probe_id)),
        "染色行应含报告同一 probe_id：{dyed:#?}"
    );
    let order = [
        "route_match",
        "service_discovery",
        "load_balance",
        "target_url",
        "probe_complete",
    ];
    for (line, name) in dyed.iter().zip(order) {
        assert!(
            line.contains(name),
            "事件顺序应为 {order:?}，实际行：{line}"
        );
    }
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

/// P99 口径：升序后取第 99 百分位（样本 ≥100 时索引安全）。
fn p99_of(samples: &[Duration]) -> Duration {
    let mut sorted = samples.to_vec();
    sorted.sort();
    let idx = (sorted.len() as f64 * 0.99).ceil() as usize;
    sorted[idx.saturating_sub(1).min(sorted.len() - 1)]
}
