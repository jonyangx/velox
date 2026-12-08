//! 集成测试共享辅助：MeshState 装配（快照注入测试缝）、假上游（请求计数）、
//! oneshot 请求工具、线程内日志捕获。
//!
//! 落位与口径见 02-architecture §6.2；装配模式与 velox-registry/tests/common
//! 一致（`tower::ServiceExt::oneshot`，进程内不占固定端口）。

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use axum::body::Bytes;
use axum::http::{HeaderName, HeaderValue, Request, StatusCode};
use axum::routing::any;
use axum::{Json, Router};
use serde_json::Value;
use tower::ServiceExt; // oneshot
use uuid::Uuid;
use velox_mesh::discovery::{Discovery, Endpoint, Snapshot};
use velox_mesh::MeshState;

/// UUID 隔离的系统临时目录（预留：当前用例均为进程内断言，无临时文件）
pub fn temp_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("velox-mesh-it-{}", Uuid::new_v4()))
}

/// 构造共享状态：Discovery 经 install_snapshot 测试缝注入快照（免起真实 registry）
pub fn make_state(services: BTreeMap<String, Vec<Endpoint>>) -> Arc<MeshState> {
    make_state_with_age(services, Some(Instant::now()))
}

/// 同 make_state，但显式指定 fetched_at：None = 快照从未拉取（E-4）；
/// 带过去时刻 = 降级旧快照（E-3/AC-7）
pub fn make_state_with_age(
    services: BTreeMap<String, Vec<Endpoint>>,
    fetched_at: Option<Instant>,
) -> Arc<MeshState> {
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

/// 单服务快捷装配：实例 (address, port) 列表按给定顺序入快照（轮询序列断言依赖顺序）
pub fn state_with_instances(service: &str, instances: &[(&str, u16)]) -> Arc<MeshState> {
    let endpoints: Vec<Endpoint> = instances
        .iter()
        .map(|(address, port)| Endpoint {
            instance_id: Uuid::new_v4(),
            address: (*address).to_string(),
            port: *port,
        })
        .collect();
    make_state(BTreeMap::from([(service.to_string(), endpoints)]))
}

/// 假上游：axum 服务 + 请求计数器，返回 (address, port, 计数 handle)。
///
/// 计数即「上游收到的请求数」（AC-1 的"计数增量=0"以"计数恒 0"断言）；响应体为
/// tag（实例标识 JSON 字符串），供轮询序列断言。绑定 127.0.0.1:0，不占固定端口。
pub async fn fake_upstream(tag: &str) -> (String, u16, Arc<AtomicUsize>) {
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_for_route = Arc::clone(&counter);
    let tag_for_route = tag.to_string();
    let app = Router::new().route(
        "/{*rest}",
        any(move |body: Bytes| {
            let counter = Arc::clone(&counter_for_route);
            let tag = tag_for_route.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = body; // 消费请求体（模拟真实上游读取）
                (StatusCode::OK, Json(Value::String(tag)))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    ("127.0.0.1".to_string(), addr.port(), counter)
}

pub fn get(uri: &str) -> Request<axum::body::Body> {
    Request::builder()
        .uri(uri)
        .body(axum::body::Body::empty())
        .unwrap()
}

pub fn post(uri: &str, body: &str) -> Request<axum::body::Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/octet-stream")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap()
}

/// 附加任意请求头（探测头与非探测头三态共用；可链式叠加）
pub fn with_header(
    mut req: Request<axum::body::Body>,
    name: &str,
    value: &str,
) -> Request<axum::body::Body> {
    req.headers_mut()
        .insert(header_name(name), header_value(value));
    req
}

/// 附加探测触发头（FR-1：`X-Velox-Trace-Probe: 1`）
pub fn with_probe(req: Request<axum::body::Body>) -> Request<axum::body::Body> {
    with_header(req, "x-velox-trace-probe", "1")
}

/// 执行请求，返回 (状态码, 响应体字符串)
pub async fn send_body(app: &Router, req: Request<axum::body::Body>) -> (u16, String) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

/// 执行请求，断言 200 并解析 JSON 响应
pub async fn send_json(app: &Router, req: Request<axum::body::Body>) -> (u16, Value) {
    let (status, body) = send_body(app, req).await;
    let value = serde_json::from_str(&body)
        .unwrap_or_else(|e| panic!("响应应为 JSON（status={status}）：{body}（{e}）"));
    (status, value)
}

/// 线程内 scoped 日志捕获（Arc<Mutex<Vec<u8>>> 作 fmt writer）：
/// 不落盘、不装全局 subscriber；异步用例在 current_thread runtime 上由本线程
/// 驱动，线程内默认订阅者可捕获其事件。
#[derive(Clone, Default)]
pub struct Capture(Arc<Mutex<Vec<u8>>>);

pub struct CaptureWriter<'a>(MutexGuard<'a, Vec<u8>>);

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

/// 进程内一次性安装全局兜底订阅者（writer = sink）。
///
/// 必要性（tracing callsite interest 缓存语义）：每个事件 callsite 在**进程内首次
/// 使用**时按当时的订阅者注册 interest——并发测试下若某用例先以「无订阅者」状态
/// 首次命中探测事件的 callsite，该 callsite 会被缓存 `Interest::never()`，之后任何
/// 用例（含 scoped 捕获用例）都无法再收到该事件。本函数保证任何事件发生之前全局
/// 订阅者已就位（fmt → io::sink，interest 恒 SOMETIMES、max_level TRACE）；捕获
/// 用例再以线程内 scoped 订阅者覆盖实际落点，互不干扰。
pub fn init_test_tracing() {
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

/// 在 scoped 订阅者下驱动一个「含真实异步 IO」的用例并捕获期间日志行。
///
/// 前置：`init_test_tracing()` 已安装全局兜底订阅者（callsite interest 不为 NEVER），
/// 因此 async 变体（guard 跨 await 存活、current_thread runtime 同线程轮询）同样
/// 可靠；探测/转发事件经由线程内默认订阅者落入捕获缓冲。
pub async fn capture_logs_async<F: Future<Output = T>, T>(fut: F) -> (T, Vec<String>) {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let out = fut.await;
    drop(guard);
    let buf = capture.0.lock().unwrap();
    let lines = String::from_utf8_lossy(&buf)
        .lines()
        .map(str::to_string)
        .collect();
    (out, lines)
}

/// 断言请求头存在性快捷方式（HeaderName 小写口径，供用例内构造）
pub fn header_name(name: &str) -> HeaderName {
    HeaderName::from_bytes(name.as_bytes()).unwrap()
}

pub fn header_value(value: &str) -> HeaderValue {
    HeaderValue::from_str(value).unwrap()
}

// —— 002 插件化夹具（MeshRuntime 形态，02-architecture §6.2） ——

use std::time::Duration;

use velox_mesh::config::PluginsConfig;
use velox_mesh::MeshRuntime;

/// 插件化运行时：按启用集合装配（默认超时锚：总 30s / 空闲 60s / drain 30s）。
pub fn make_runtime(
    services: BTreeMap<String, Vec<Endpoint>>,
    enabled: &[&str],
) -> Arc<MeshRuntime> {
    let cfg = PluginsConfig {
        enabled: enabled.iter().map(|s| s.to_string()).collect(),
        ..PluginsConfig::default()
    };
    make_runtime_with_config(services, cfg)
}

/// 插件化运行时：完整 PluginsConfig 自由度（版本声明/drain/h3 参数）。
pub fn make_runtime_with_config(
    services: BTreeMap<String, Vec<Endpoint>>,
    plugins_cfg: PluginsConfig,
) -> Arc<MeshRuntime> {
    make_runtime_with_factories(
        services,
        plugins_cfg,
        velox_mesh::plugins::builtin_factories(),
    )
}

/// 插件化运行时：注入自定义工厂清单（panic 注入等故障注入用例，§6.2 lifecycle）。
pub fn make_runtime_with_factories(
    services: BTreeMap<String, Vec<Endpoint>>,
    plugins_cfg: PluginsConfig,
    factories: Vec<velox_mesh::plugins::PluginFactory>,
) -> Arc<MeshRuntime> {
    let discovery = Discovery::new("http://127.0.0.1:1".to_string(), reqwest::Client::new());
    discovery.install_snapshot(Arc::new(Snapshot {
        services,
        fetched_at: Some(Instant::now()),
    }));
    let mesh = Arc::new(MeshState {
        discovery: Arc::new(discovery),
        http: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap(),
        started_at: Instant::now(),
    });
    let plugins = Arc::new(
        velox_mesh::plugins::PluginRegistry::new(&plugins_cfg, factories)
            .expect("测试插件配置必然合法"),
    );
    Arc::new(MeshRuntime {
        mesh,
        plugins,
        protection: Arc::new(velox_mesh::protection::ProtectionManager::disabled_default()),
        policy_sync: velox_mesh::policy_sync::PolicySyncTracker::disabled(),
        metrics: velox_common::metrics::MetricsRegistry::new(),
        http_stream: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .build()
            .unwrap(),
        request_timeout: Duration::from_secs(30),
        stream_idle_timeout: Duration::from_secs(60),
    })
}

/// 数据面插件化路由快捷构造（oneshot 用）。
pub fn plugin_router(rt: Arc<MeshRuntime>) -> Router {
    velox_mesh::api::plugin_inbound_router(rt)
}

/// 管理面路由快捷构造（oneshot 用）。
pub fn admin_router(rt: Arc<MeshRuntime>) -> Router {
    velox_mesh::api::admin_router(rt)
}

/// 管理面 GET /api/v1/mesh/plugins 快捷请求。
pub fn plugins_list() -> Request<axum::body::Body> {
    Request::builder()
        .uri("/api/v1/mesh/plugins")
        .body(axum::body::Body::empty())
        .unwrap()
}

/// 管理面 POST enable/disable 快捷请求。
pub fn plugin_op(name: &str, op: &str) -> Request<axum::body::Body> {
    Request::builder()
        .method("POST")
        .uri(format!("/api/v1/mesh/plugins/{name}/{op}"))
        .body(axum::body::Body::empty())
        .unwrap()
}

/// 单服务实例快捷注入（MeshRuntime 形态）。
pub fn runtime_with_instances(
    service: &str,
    instances: &[(&str, u16)],
    enabled: &[&str],
) -> Arc<MeshRuntime> {
    let endpoints: Vec<Endpoint> = instances
        .iter()
        .map(|(address, port)| Endpoint {
            instance_id: Uuid::new_v4(),
            address: (*address).to_string(),
            port: *port,
        })
        .collect();
    make_runtime(BTreeMap::from([(service.to_string(), endpoints)]), enabled)
}
