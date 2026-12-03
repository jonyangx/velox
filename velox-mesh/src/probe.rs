//! 链路探测（trace staining）：数据面 `/proxy/{service}/*` 探测模式的领域逻辑。
//!
//! 探测 = 同步四步链路模拟（route_match → service_discovery → load_balance →
//! target_url），在第 5 步（向上游发送请求）之前截断：只读消费本地快照，零上游
//! 请求、零控制面调用、零共享状态写入。每步发射一条以编译期常量
//! [`crate::proxy::PROBE_LOG_KEYWORD`] 开头、带 `probe_id` 结构化字段的 INFO 事件，
//! 末尾补一条 `probe_complete` 收束事件；探测结论以 200 + JSON 报告返回调用方
//! （Q4：异常链路是报告内的 `result` 取值，不产生 5xx、不进错误路径）。

use std::time::Instant;

use axum::http::{HeaderMap, Method};
use serde::Serialize;
use uuid::Uuid;

use crate::proxy::{
    build_target_url, is_hop_by_hop, normalized_forward_path, original_path, PROBE_LOG_KEYWORD,
};
use crate::MeshState;

/// 探测报告（FR-3 schema 定稿，02-architecture §4.3）：v0.x 内字段只增不删（宪章 §VI）。
#[derive(Debug, Serialize)]
pub struct ProbeReport {
    /// uuid v4，一次探测全程唯一（染色日志的串联键）
    pub probe_id: Uuid,
    /// ok | no_such_service | no_healthy_instance
    pub result: ProbeResult,
    /// 所用快照年龄（秒）；None = 快照从未成功拉取（E-4）→ JSON null。
    /// 提升至报告顶层使 AC-7 断言不依赖步骤数组下标
    pub snapshot_age_secs: Option<u64>,
    /// 探测入口信息
    pub request: ProbeRequest,
    /// 链路步骤数组：成功恒 4 步；异常 2 步（终止于 service_discovery，AC-6）
    pub steps: Vec<ProbeStep>,
}

/// 探测结论（Q4：异常链路是报告内取值而非错误）。
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProbeResult {
    Ok,
    NoSuchService,
    NoHealthyInstance,
}

impl ProbeResult {
    /// 与 serde snake_case 序列化一致的字面值（染色日志与断言复用，双通道同源）。
    pub fn as_str(&self) -> &'static str {
        match self {
            ProbeResult::Ok => "ok",
            ProbeResult::NoSuchService => "no_such_service",
            ProbeResult::NoHealthyInstance => "no_healthy_instance",
        }
    }
}

/// 探测入口信息（Q8：query 原样呈现；请求头只记名、永不记值，敏感面为零）。
#[derive(Debug, Serialize)]
pub struct ProbeRequest {
    pub method: String,
    /// 原始完整路径（含 /proxy/{service} 前缀，不含 query）
    pub path: String,
    /// 原样呈现（内网调试定位；N-3：query 可能含敏感参数，脱敏列范围外）
    pub query: Option<String>,
    /// 将被转发的请求头**名**列表（过滤 hop-by-hop，与转发同口径）。
    /// 对所有头一律只记名不记值（NFR-4：authorization/cookie 类敏感头零值暴露）
    pub forwarded_header_names: Vec<String>,
}

/// 链路步骤（`step` 为 tag 字段：route_match / service_discovery / load_balance /
/// target_url，与 FR-2 四步一一对应）。
#[derive(Debug, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum ProbeStep {
    RouteMatch {
        service: String,
        method: String,
        sub_path: String,
    },
    ServiceDiscovery {
        found: bool,
        healthy_instances: usize,
    },
    LoadBalance {
        strategy: &'static str,
        preview: bool,
        selected: SelectedInstance,
    },
    TargetUrl {
        url: String,
    },
}

/// 负载均衡预览选中的实例三元组。
#[derive(Debug, Clone, Serialize)]
pub struct SelectedInstance {
    pub instance_id: Uuid,
    pub address: String,
    pub port: u16,
}

/// 同步执行四步链路模拟并发射染色事件；无 await、无锁写、无网络调用。
///
/// 事件序列（02-architecture §4.4/§4.6）：成功探测恒 5 条——
/// ①route_match → ②service_discovery → ③load_balance → ④target_url →
/// ⑤probe_complete；异常探测 ①②⑤ 共 3 条（终止于服务发现步）。
/// 事件与报告步骤同源构造，杜绝「日志与报告不一致」（FR-4 双通道一致性）。
/// NFR-4：全程禁 unwrap()/expect()——快照访问复用 `peek()` 的 Arc 克隆，无锁操作代码。
pub fn run_probe(
    state: &MeshState,
    service: &str,
    rest: &str,
    method: &Method,
    headers: &HeaderMap,
    query: Option<&str>,
) -> ProbeReport {
    let started = Instant::now();
    let probe_id = Uuid::new_v4();
    let path = original_path(service, rest);
    let sub_path = normalized_forward_path(rest);

    // 请求头事实：与转发同口径过滤 hop-by-hop；只记名、永不记值（NFR-4）
    let forwarded_header_names: Vec<String> = headers
        .keys()
        .filter(|name| !is_hop_by_hop(name))
        .map(|name| name.as_str().to_string())
        .collect();

    // step1 route_match（事件 ①）：入口路由匹配（service 解析、method/path 记录）
    let step_route = ProbeStep::RouteMatch {
        service: service.to_string(),
        method: method.as_str().to_string(),
        sub_path: sub_path.clone(),
    };
    tracing::info!(
        probe_id = %probe_id,
        service = %service,
        method = %method,
        sub_path = %sub_path,
        "{} route_match", PROBE_LOG_KEYWORD
    );

    // step2 service_discovery（事件 ②）：只读 peek，两态区分（AC-6/N-2），含快照年龄
    let peek = state.discovery.peek(service);
    let snapshot_age_secs = peek.snapshot.age_secs();
    let step_discovery = ProbeStep::ServiceDiscovery {
        found: peek.found,
        healthy_instances: peek.healthy_instances,
    };
    tracing::info!(
        probe_id = %probe_id,
        service = %service,
        found = peek.found,
        healthy_instances = peek.healthy_instances,
        "{} service_discovery", PROBE_LOG_KEYWORD
    );

    // step3/step4 依赖预览选中实例；两类异常终止于服务发现步（步骤即 2 条）
    let (result, steps) = match peek.selected {
        None if !peek.found => (ProbeResult::NoSuchService, vec![step_route, step_discovery]),
        None => (
            ProbeResult::NoHealthyInstance,
            vec![step_route, step_discovery],
        ),
        Some(endpoint) => {
            // step3 load_balance（事件 ③）：只读预览，不推进轮询游标（FR-6/AC-5）
            let selected = SelectedInstance {
                instance_id: endpoint.instance_id,
                address: endpoint.address.clone(),
                port: endpoint.port,
            };
            tracing::info!(
                probe_id = %probe_id,
                service = %service,
                strategy = "round_robin",
                preview = true,
                instance_id = %selected.instance_id,
                address = %selected.address,
                port = selected.port,
                "{} load_balance", PROBE_LOG_KEYWORD
            );
            let step_balance = ProbeStep::LoadBalance {
                strategy: "round_robin",
                preview: true,
                selected,
            };

            // step4 target_url（事件 ④）：与真实转发共用同一构造 helper（A-3 单一事实源）
            let url = build_target_url(&endpoint.base_url(), rest, query);
            tracing::info!(
                probe_id = %probe_id,
                service = %service,
                url = %url,
                "{} target_url", PROBE_LOG_KEYWORD
            );
            let step_url = ProbeStep::TargetUrl { url };

            (
                ProbeResult::Ok,
                vec![step_route, step_discovery, step_balance, step_url],
            )
        }
    };

    // probe_complete 收束事件（事件 ⑤）：result / 步数 / 总耗时（微秒）
    let elapsed_us = started.elapsed().as_micros() as u64;
    tracing::info!(
        probe_id = %probe_id,
        result = result.as_str(),
        steps = steps.len(),
        elapsed_us = elapsed_us,
        "{} probe_complete", PROBE_LOG_KEYWORD
    );

    ProbeReport {
        probe_id,
        result,
        snapshot_age_secs,
        request: ProbeRequest {
            method: method.as_str().to_string(),
            path,
            query: query.map(str::to_string),
            forwarded_header_names,
        },
        steps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::Duration;

    use crate::discovery::{Discovery, Endpoint, Snapshot};

    type Services = BTreeMap<String, Vec<Endpoint>>;

    fn endpoint(address: &str, port: u16) -> Endpoint {
        Endpoint {
            instance_id: Uuid::new_v4(),
            address: address.to_string(),
            port,
        }
    }

    fn mesh_state_with(services: Services, fetched_at: Option<Instant>) -> Arc<MeshState> {
        let discovery = Discovery::new("http://127.0.0.1:1".to_string(), reqwest::Client::new());
        discovery.install_snapshot(Arc::new(Snapshot {
            services,
            fetched_at,
        }));
        Arc::new(MeshState {
            discovery: Arc::new(discovery),
            http: reqwest::Client::new(),
            started_at: Instant::now(),
        })
    }

    fn one_instance_state() -> Arc<MeshState> {
        mesh_state_with(
            BTreeMap::from([("svc-a".to_string(), vec![endpoint("10.0.0.1", 9000)])]),
            Some(Instant::now()),
        )
    }

    /// 线程内 scoped 日志捕获：Arc<Mutex<Vec<u8>>> 作 fmt writer（不落盘、不装全局
    /// subscriber，AC-2 权威自动化口径，02-architecture §6.1）。
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    struct CaptureWriter<'a>(MutexGuard<'a, Vec<u8>>);

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = CaptureWriter<'a>;

        fn make_writer(&'a self) -> Self::Writer {
            CaptureWriter(self.0.lock().unwrap())
        }
    }

    impl Write for CaptureWriter<'_> {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.0.flush()
        }
    }

    /// 进程内一次性全局兜底订阅者（writer = sink）：与 tests/common::init_test_tracing
    /// 同理——保证探测事件 callsite 的 interest 缓存为 SOMETIMES，不因并发用例以
    /// 「无订阅者」状态首次命中而永久缓存 NEVER（tracing callsite interest 语义）。
    fn init_test_tracing() {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            let _ = tracing::subscriber::set_global_default(
                tracing_subscriber::fmt()
                    .with_writer(std::io::sink)
                    .with_ansi(false)
                    .finish(),
            );
        });
    }

    fn capture_logs<F: FnOnce()>(f: F) -> Vec<String> {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let buf = capture.0.lock().unwrap();
        String::from_utf8_lossy(&buf)
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn success_probe_emits_five_dyed_events_in_order() {
        init_test_tracing();
        let state = one_instance_state();
        let mut report = None;
        let lines = capture_logs(|| {
            report = Some(run_probe(
                &state,
                "svc-a",
                "api/v1/greeting/velox",
                &Method::GET,
                &HeaderMap::new(),
                Some("a=1"),
            ));
        });
        let report = report.unwrap();
        let probe_id = report.probe_id.to_string();

        let dyed: Vec<&String> = lines
            .iter()
            .filter(|line| line.contains(PROBE_LOG_KEYWORD))
            .collect();
        assert!(
            dyed.len() >= 5,
            "成功探测应发射 ≥5 条染色事件，实际 {} 条：{lines:#?}",
            dyed.len()
        );
        // FR-4：同次探测全部行共享同一 probe_id
        assert!(
            dyed.iter().all(|line| line.contains(&probe_id)),
            "染色行应全部含同一 probe_id（{probe_id}）：{dyed:#?}"
        );
        // AC-2：时间序还原四步 + 收束（§4.4 事件序号对齐五事件序列）
        let expected_order = [
            "route_match",
            "service_discovery",
            "load_balance",
            "target_url",
            "probe_complete",
        ];
        for (line, name) in dyed.iter().zip(expected_order) {
            assert!(
                line.contains(name),
                "事件应按 {expected_order:?} 顺序排列，实际行：{line}"
            );
        }
        // 步骤事实与报告同源：5 条 = 4 步骤事件 + 1 收束
        assert_eq!(dyed.len(), 5);
        assert_eq!(report.steps.len(), 4);
    }

    #[test]
    fn abnormal_probe_emits_three_dyed_events_without_forward_steps() {
        init_test_tracing();
        // 场景 a：服务不存在（E-1）——终止于服务发现步，无 LB/URL 步事件
        let state = mesh_state_with(BTreeMap::new(), Some(Instant::now()));
        let mut report = None;
        let lines = capture_logs(|| {
            report = Some(run_probe(
                &state,
                "ghost",
                "ping",
                &Method::GET,
                &HeaderMap::new(),
                None,
            ));
        });
        let report = report.unwrap();
        assert_eq!(report.result, ProbeResult::NoSuchService);
        let dyed: Vec<&String> = lines
            .iter()
            .filter(|line| line.contains(PROBE_LOG_KEYWORD))
            .collect();
        assert_eq!(dyed.len(), 3, "异常探测应恒 3 条事件（①②⑤）：{dyed:#?}");
        let expected_order = ["route_match", "service_discovery", "probe_complete"];
        for (line, name) in dyed.iter().zip(expected_order) {
            assert!(
                line.contains(name),
                "异常事件顺序应为 {expected_order:?}，实际行：{line}"
            );
        }
        assert!(
            dyed.iter()
                .all(|line| !line.contains("load_balance") && !line.contains("target_url")),
            "异常探测不得发射转发步事件：{dyed:#?}"
        );

        // 场景 b：服务存在但无健康实例（E-2）——同 3 条口径
        let state = mesh_state_with(
            BTreeMap::from([("svc-empty".to_string(), Vec::new())]),
            Some(Instant::now()),
        );
        let mut report = None;
        let lines = capture_logs(|| {
            report = Some(run_probe(
                &state,
                "svc-empty",
                "ping",
                &Method::GET,
                &HeaderMap::new(),
                None,
            ));
        });
        let report = report.unwrap();
        assert_eq!(report.result, ProbeResult::NoHealthyInstance);
        let dyed: Vec<&String> = lines
            .iter()
            .filter(|line| line.contains(PROBE_LOG_KEYWORD))
            .collect();
        assert_eq!(dyed.len(), 3, "无健康实例探测应恒 3 条事件：{dyed:#?}");
    }

    #[test]
    fn report_serializes_snake_case_contract() {
        init_test_tracing();
        // FR-3/02 §4.3：冻结最低字段集 probe_id/result/steps/request（snake_case）+
        // 步骤 tag 与 AC 判定字段路径
        let state = one_instance_state();
        let report = run_probe(
            &state,
            "svc-a",
            "api/v1/greeting/velox",
            &Method::GET,
            &HeaderMap::new(),
            Some("a=1"),
        );
        let value = serde_json::to_value(&report).unwrap();
        for key in [
            "probe_id",
            "result",
            "snapshot_age_secs",
            "request",
            "steps",
        ] {
            assert!(value.get(key).is_some(), "报告缺少冻结字段 {key}：{value}");
        }
        assert_eq!(value["result"], "ok");
        let steps = value["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[0]["step"], "route_match");
        assert_eq!(steps[0]["service"], "svc-a");
        assert_eq!(steps[0]["method"], "GET");
        assert_eq!(steps[0]["sub_path"], "/api/v1/greeting/velox");
        assert_eq!(steps[1]["step"], "service_discovery");
        assert_eq!(steps[1]["found"], true);
        assert_eq!(steps[1]["healthy_instances"], 1);
        assert_eq!(steps[2]["step"], "load_balance");
        assert_eq!(steps[2]["strategy"], "round_robin");
        assert_eq!(steps[2]["preview"], true);
        assert!(steps[2]["selected"]["instance_id"].is_string());
        assert_eq!(steps[2]["selected"]["address"], "10.0.0.1");
        assert_eq!(steps[2]["selected"]["port"], 9000);
        assert_eq!(steps[3]["step"], "target_url");
        assert_eq!(
            steps[3]["url"],
            "http://10.0.0.1:9000/api/v1/greeting/velox?a=1"
        );
        // request 信息（02 §4.3 字段路径）
        assert_eq!(value["request"]["method"], "GET");
        assert_eq!(
            value["request"]["path"],
            "/proxy/svc-a/api/v1/greeting/velox"
        );
        assert_eq!(value["request"]["query"], "a=1");
        // AC-7 断言口径：快照年龄在报告顶层且为数值
        assert!(value["snapshot_age_secs"].is_u64());
    }

    #[test]
    fn absent_snapshot_yields_null_age_and_no_such_service() {
        init_test_tracing();
        // E-4：快照从未成功拉取——如实报告、age=null、不 panic
        let discovery = Discovery::new("http://127.0.0.1:1".to_string(), reqwest::Client::new());
        let state = Arc::new(MeshState {
            discovery: Arc::new(discovery),
            http: reqwest::Client::new(),
            started_at: Instant::now(),
        });
        let report = run_probe(&state, "svc-x", "", &Method::GET, &HeaderMap::new(), None);
        assert_eq!(report.result, ProbeResult::NoSuchService);
        assert_eq!(report.snapshot_age_secs, None);
        assert_eq!(report.steps.len(), 2);
        let value = serde_json::to_value(&report).unwrap();
        assert!(value["snapshot_age_secs"].is_null());
        assert_eq!(value["request"]["path"], "/proxy/svc-x");
        assert!(value["request"]["query"].is_null());
    }

    #[test]
    fn stale_snapshot_age_is_reported() {
        init_test_tracing();
        // AC-7/E-3：registry 停机降级——消费带年龄的旧快照，年龄如实上报告
        let state = mesh_state_with(
            BTreeMap::from([("svc-a".to_string(), vec![endpoint("10.0.0.1", 9000)])]),
            Some(Instant::now() - Duration::from_secs(7)),
        );
        let report = run_probe(
            &state,
            "svc-a",
            "ping",
            &Method::GET,
            &HeaderMap::new(),
            None,
        );
        assert_eq!(report.result, ProbeResult::Ok);
        assert!(
            report.snapshot_age_secs >= Some(7),
            "降级快照年龄应 ≥ 7s，实际 {:?}",
            report.snapshot_age_secs
        );
    }

    #[test]
    fn sensitive_header_values_never_enter_report() {
        init_test_tracing();
        // NFR-4/Q8：头一律只记名不记值；hop-by-hop 头与转发同口径过滤
        let state = one_instance_state();
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer top-secret".parse().unwrap());
        headers.insert("cookie", "session=classified".parse().unwrap());
        headers.insert("connection", "close".parse().unwrap());

        let report = run_probe(&state, "svc-a", "ping", &Method::GET, &headers, None);
        let names = &report.request.forwarded_header_names;
        assert_eq!(
            names.len(),
            2,
            "hop-by-hop 头应被过滤，敏感头只记名：{names:?}"
        );
        assert!(names.iter().all(|n| n == "authorization" || n == "cookie"));
        let serialized = serde_json::to_string(&report).unwrap();
        for secret in ["top-secret", "classified", "Bearer"] {
            assert!(
                !serialized.contains(secret),
                "头值 '{secret}' 不得出现在任何序列化输出"
            );
        }
    }

    #[test]
    fn probe_ids_are_unique_across_runs() {
        init_test_tracing();
        let state = one_instance_state();
        let r1 = run_probe(
            &state,
            "svc-a",
            "ping",
            &Method::GET,
            &HeaderMap::new(),
            None,
        );
        let r2 = run_probe(
            &state,
            "svc-a",
            "ping",
            &Method::GET,
            &HeaderMap::new(),
            None,
        );
        assert_ne!(
            r1.probe_id, r2.probe_id,
            "两次探测 id 必须互异（TC-02 唯一性）"
        );
    }
}
