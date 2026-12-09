//! 跨子系统复用的本地 Mock Server 集合（全部绑定 `127.0.0.1:0`、Drop 自动关停）。
//!
//! 契约严格对齐 `velox-mono/docs/subsystems.md` 与
//! `velox-mono/docs/specs/003-velox-client/semantic-spec.md`：
//! - [`MockRegistryServer`]：模拟 `velox-registry`（注册/心跳/注销/服务列表/实例查询/watch 长轮询 + 故障注入）；
//! - [`MockConfigServer`]：模拟 `velox-config`（namespace/key 读写删、watch 长轮询、429 限流序列、故障注入）；
//! - [`MockMeshServer`]：模拟 `velox-mesh` 数据面 `/proxy/{service}[/*rest]` 与错误/头校验；
//! - [`MockUpstreamServer`]：模拟 HTTP/1.1 业务上游（请求计数、路径/头/体记录、SSE 流、故障与慢响应）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

// ============================================================================
// 通用启动辅助与记录模型
// ============================================================================

/// 被 Mock Server 记录到的单条请求快照。
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

fn headers_to_map(headers: &HeaderMap) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in headers {
        if let Ok(s) = v.to_str() {
            out.insert(k.as_str().to_lowercase(), s.to_string());
        }
    }
    out
}

async fn spawn_axum(router: Router) -> (String, u16, oneshot::Sender<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("Mock Server 绑定 127.0.0.1:0 失败");
    let addr = listener.local_addr().expect("读取 Mock Server 地址失败");
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    (format!("http://{addr}"), addr.port(), tx)
}

// ============================================================================
// 1. MockRegistryServer
// ============================================================================

/// 与 `velox-registry` `InstanceView` 严格对齐的 Mock 实例结构。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MockInstance {
    pub id: String,
    pub service: String,
    pub address: String,
    pub port: u16,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    pub seconds_since_heartbeat: u64,
    pub healthy: bool,
    #[serde(default)]
    pub draining: bool,
}

#[derive(Serialize)]
struct MockInstanceView<'a> {
    id: &'a str,
    service: &'a str,
    address: &'a str,
    port: u16,
    metadata: &'a BTreeMap<String, String>,
    seconds_since_heartbeat: u64,
    healthy: bool,
    status: &'static str,
}

impl MockInstance {
    pub fn healthy(service: &str, address: &str, port: u16) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            service: service.to_string(),
            address: address.to_string(),
            port,
            metadata: BTreeMap::new(),
            seconds_since_heartbeat: 0,
            healthy: true,
            draining: false,
        }
    }

    pub fn status(&self) -> &'static str {
        if self.draining {
            "draining"
        } else if self.healthy {
            "healthy"
        } else {
            "unhealthy"
        }
    }

    fn as_view(&self) -> MockInstanceView<'_> {
        MockInstanceView {
            id: &self.id,
            service: &self.service,
            address: &self.address,
            port: self.port,
            metadata: &self.metadata,
            seconds_since_heartbeat: self.seconds_since_heartbeat,
            healthy: self.healthy && !self.draining,
            status: self.status(),
        }
    }
}

#[derive(Default)]
struct RegistryInner {
    version: u64,
    services: BTreeMap<String, Vec<MockInstance>>,
    unavailable: bool,
    fail_service_instances: HashSet<String>,
    heartbeat_404: bool,
    persist_failed: bool,
    delay: Duration,
    recorded: Vec<RecordedRequest>,
}

/// `MockRegistryServer` 控制句柄：支持动态更新快照、注入故障与查询请求记录。
pub struct MockRegistryControl {
    inner: Mutex<RegistryInner>,
    version_tx: watch::Sender<u64>,
    requests: AtomicUsize,
}

impl MockRegistryControl {
    fn new() -> (Arc<Self>, watch::Receiver<u64>) {
        let (version_tx, version_rx) = watch::channel(0u64);
        (
            Arc::new(Self {
                inner: Mutex::new(RegistryInner::default()),
                version_tx,
                requests: AtomicUsize::new(0),
            }),
            version_rx,
        )
    }

    /// 整体替换服务快照并推进 version（唤醒所有挂起中的 watch）。
    pub fn set_services(&self, services: BTreeMap<String, Vec<MockInstance>>) -> u64 {
        let next = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.services = services;
            g.version += 1;
            g.version
        };
        let _ = self.version_tx.send(next);
        next
    }

    /// 便捷更新单个服务的实例列表并推进 version。
    pub fn set_service_instances(&self, service: &str, instances: Vec<MockInstance>) -> u64 {
        let next = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if instances.is_empty() {
                g.services.remove(service);
            } else {
                g.services.insert(service.to_string(), instances);
            }
            g.version += 1;
            g.version
        };
        let _ = self.version_tx.send(next);
        next
    }

    /// 注入控制面整体不可用（503 `service_unavailable`）。
    pub fn set_unavailable(&self, unavailable: bool) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unavailable = unavailable;
    }

    /// 注入单服务实例查询失败（500），验证 mesh 单服务降级不影响其他服务。
    pub fn set_fail_service_instances(&self, service: &str, fail: bool) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if fail {
            g.fail_service_instances.insert(service.to_string());
        } else {
            g.fail_service_instances.remove(service);
        }
    }

    /// 注入心跳 404 `instance_not_found`。
    pub fn set_heartbeat_404(&self, enabled: bool) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .heartbeat_404 = enabled;
    }

    /// 注入注册/注销写穿落盘失败（500 `persist_failed`）。
    pub fn set_persist_failed(&self, enabled: bool) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .persist_failed = enabled;
    }

    /// 注入统一响应延迟（模拟慢控制面 / 超时）。
    pub fn set_delay(&self, delay: Duration) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).delay = delay;
    }

    pub fn request_count(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recorded
            .clone()
    }

    pub fn clear_recorded(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recorded
            .clear();
        self.requests.store(0, Ordering::SeqCst);
    }

    fn record(&self, method: &Method, uri: &Uri, headers: &HeaderMap, body: &[u8]) {
        self.requests.fetch_add(1, Ordering::SeqCst);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.recorded.push(RecordedRequest {
            method: method.as_str().to_string(),
            path: uri.path().to_string(),
            query: uri.query().map(str::to_string),
            headers: headers_to_map(headers),
            body: body.to_vec(),
        });
    }
}

/// 本地 Mock Registry Server（Drop 时自动优雅关闭）。
pub struct MockRegistryServer {
    base_url: String,
    port: u16,
    control: Arc<MockRegistryControl>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl MockRegistryServer {
    pub async fn start() -> Self {
        let (control, _rx) = MockRegistryControl::new();
        let router = Router::new()
            .route("/healthz", get(reg_healthz))
            .route("/api/v1/registry/services", get(reg_list_services))
            .route(
                "/api/v1/registry/services/{name}/instances",
                post(reg_register).get(reg_list_instances),
            )
            .route(
                "/api/v1/registry/services/{name}/instances/{id}/heartbeat",
                put(reg_heartbeat),
            )
            .route(
                "/api/v1/registry/services/{name}/instances/{id}/status",
                put(reg_set_status),
            )
            .route(
                "/api/v1/registry/services/{name}/instances/{id}",
                delete(reg_deregister),
            )
            .route("/api/v1/registry/watch", get(reg_watch))
            .with_state(Arc::clone(&control));
        let (base_url, port, shutdown) = spawn_axum(router).await;
        Self {
            base_url,
            port,
            control,
            shutdown: Some(shutdown),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn control(&self) -> &Arc<MockRegistryControl> {
        &self.control
    }

    /// 主动停机（模拟注册中心彻底宕机 / 连接拒绝）。
    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for MockRegistryServer {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn reg_check_fault(ctrl: &MockRegistryControl) -> Option<Response> {
    let (delay, unavailable) = {
        let g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        (g.delay, g.unavailable)
    };
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    if unavailable {
        return Some(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "code": "service_unavailable",
                    "message": "mock registry unavailable"
                })),
            )
                .into_response(),
        );
    }
    None
}

async fn reg_healthz(
    State(ctrl): State<Arc<MockRegistryControl>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    if let Some(err) = reg_check_fault(&ctrl).await {
        return err;
    }
    (
        StatusCode::OK,
        Json(json!({ "status": "ok", "service": "velox-registry" })),
    )
        .into_response()
}

async fn reg_list_services(
    State(ctrl): State<Arc<MockRegistryControl>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    if let Some(err) = reg_check_fault(&ctrl).await {
        return err;
    }
    let names: Vec<String> = {
        let g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.services.keys().cloned().collect()
    };
    (StatusCode::OK, Json(names)).into_response()
}

#[derive(Deserialize)]
struct RegRegisterReq {
    address: String,
    port: u16,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
}

async fn reg_register(
    State(ctrl): State<Arc<MockRegistryControl>>,
    Path(service): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    ctrl.record(&method, &uri, &headers, &body);
    if let Some(err) = reg_check_fault(&ctrl).await {
        return err;
    }
    let req: RegRegisterReq = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "code": "invalid_parameter", "message": e.to_string() })),
            )
                .into_response();
        }
    };
    let (persist_failed, view, next_version) = {
        let mut g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.persist_failed {
            (true, None, g.version)
        } else {
            let inst = MockInstance {
                id: Uuid::new_v4().to_string(),
                service: service.clone(),
                address: req.address,
                port: req.port,
                metadata: req.metadata,
                seconds_since_heartbeat: 0,
                healthy: true,
                draining: false,
            };
            g.services.entry(service).or_default().push(inst.clone());
            g.version += 1;
            (false, Some(inst), g.version)
        }
    };
    if persist_failed {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "code": "persist_failed", "message": "mock persist failure" })),
        )
            .into_response();
    }
    let _ = ctrl.version_tx.send(next_version);
    match view {
        Some(inst) => (StatusCode::OK, Json(inst.as_view())).into_response(),
        None => (StatusCode::OK, Json(Value::Null)).into_response(),
    }
}

#[derive(Deserialize)]
struct RegListQuery {
    healthy: Option<bool>,
}

async fn reg_list_instances(
    State(ctrl): State<Arc<MockRegistryControl>>,
    Path(service): Path<String>,
    Query(q): Query<RegListQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    if let Some(err) = reg_check_fault(&ctrl).await {
        return err;
    }
    let g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
    if g.fail_service_instances.contains(&service) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "code": "internal_error",
                "message": format!("mock failure for service {service}")
            })),
        )
            .into_response();
    }
    let Some(list) = g.services.get(&service) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "code": "service_not_found",
                "message": format!("service '{service}' not found")
            })),
        )
            .into_response();
    };
    let filtered: Vec<MockInstance> = if q.healthy.unwrap_or(false) {
        list.iter()
            .filter(|i| i.healthy && !i.draining)
            .cloned()
            .collect()
    } else {
        list.clone()
    };
    drop(g);
    let views: Vec<MockInstanceView<'_>> = filtered.iter().map(MockInstance::as_view).collect();
    (StatusCode::OK, Json(views)).into_response()
}

async fn reg_heartbeat(
    State(ctrl): State<Arc<MockRegistryControl>>,
    Path((service, id)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    if let Some(err) = reg_check_fault(&ctrl).await {
        return err;
    }
    let mut g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
    if g.heartbeat_404 {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "code": "instance_not_found",
                "message": format!("instance '{id}' not found in service '{service}'")
            })),
        )
            .into_response();
    }
    if let Some(list) = g.services.get_mut(&service) {
        if let Some(inst) = list.iter_mut().find(|i| i.id == id) {
            inst.seconds_since_heartbeat = 0;
            inst.healthy = !inst.draining;
            return (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
        }
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "code": "instance_not_found",
            "message": format!("instance '{id}' not found in service '{service}'")
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct RegSetStatusReq {
    status: String,
}

async fn reg_set_status(
    State(ctrl): State<Arc<MockRegistryControl>>,
    Path((service, id)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    ctrl.record(&method, &uri, &headers, &body);
    if let Some(err) = reg_check_fault(&ctrl).await {
        return err;
    }
    let req: RegSetStatusReq = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "code": "invalid_parameter", "message": e.to_string() })),
            )
                .into_response();
        }
    };
    let draining = match req.status.trim().to_ascii_lowercase().as_str() {
        "draining" => true,
        "healthy" => false,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "code": "invalid_parameter",
                    "message": format!("status={}（仅支持 \"draining\" 或 \"healthy\"）", req.status)
                })),
            )
                .into_response();
        }
    };
    let outcome = {
        let mut g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.persist_failed {
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "persist_failed",
                "mock persist failure".to_string(),
            ))
        } else {
            match g.services.get_mut(&service) {
                None => Err((
                    StatusCode::NOT_FOUND,
                    "service_not_found",
                    format!("service '{service}' not found"),
                )),
                Some(list) => match list.iter_mut().find(|i| i.id == id) {
                    None => Err((
                        StatusCode::NOT_FOUND,
                        "instance_not_found",
                        format!("instance '{id}' not found in service '{service}'"),
                    )),
                    Some(inst) => {
                        let changed = inst.draining != draining || inst.healthy != !draining;
                        inst.draining = draining;
                        inst.healthy = !draining;
                        let updated = inst.clone();
                        if changed {
                            g.version += 1;
                        }
                        Ok((updated, changed, g.version))
                    }
                },
            }
        }
    };
    match outcome {
        Ok((inst, changed, next_version)) => {
            if changed {
                ctrl.version_tx.send_replace(next_version);
            }
            (StatusCode::OK, Json(inst.as_view())).into_response()
        }
        Err((status, code, message)) => {
            (status, Json(json!({ "code": code, "message": message }))).into_response()
        }
    }
}

async fn reg_deregister(
    State(ctrl): State<Arc<MockRegistryControl>>,
    Path((service, id)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    if let Some(err) = reg_check_fault(&ctrl).await {
        return err;
    }
    let (persist_failed, removed, next_version) = {
        let mut g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.persist_failed {
            (true, false, g.version)
        } else {
            let mut found = false;
            if let Some(list) = g.services.get_mut(&service) {
                let before = list.len();
                list.retain(|i| i.id != id);
                found = list.len() != before;
                if list.is_empty() {
                    g.services.remove(&service);
                }
            }
            if found {
                g.version += 1;
            }
            (false, found, g.version)
        }
    };
    if persist_failed {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "code": "persist_failed", "message": "mock persist failure" })),
        )
            .into_response();
    }
    if !removed {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "code": "instance_not_found",
                "message": format!("instance '{id}' not found in service '{service}'")
            })),
        )
            .into_response();
    }
    let _ = ctrl.version_tx.send(next_version);
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

#[derive(Deserialize)]
struct RegWatchQuery {
    index: Option<u64>,
    timeout_secs: Option<u64>,
}

async fn reg_watch(
    State(ctrl): State<Arc<MockRegistryControl>>,
    Query(q): Query<RegWatchQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    if let Some(err) = reg_check_fault(&ctrl).await {
        return err;
    }
    let timeout_secs = match q.timeout_secs {
        None => 30,
        Some(0) | Some(301..) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "code": "invalid_parameter",
                    "message": format!("invalid timeout_secs={:?}", q.timeout_secs)
                })),
            )
                .into_response();
        }
        Some(t) => t,
    };
    let mut rx = ctrl.version_tx.subscribe();
    let (current_version, current_services) = {
        let g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        (g.version, g.services.clone())
    };
    if q.index != Some(current_version) {
        let views: BTreeMap<&String, Vec<MockInstanceView<'_>>> = current_services
            .iter()
            .map(|(k, list)| (k, list.iter().map(MockInstance::as_view).collect()))
            .collect();
        return (
            StatusCode::OK,
            Json(json!({ "index": current_version, "services": views })),
        )
            .into_response();
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        tokio::select! {
            changed = rx.changed() => {
                if changed.is_err() {
                    break;
                }
                if *rx.borrow_and_update() != current_version {
                    break;
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                break;
            }
        }
    }
    let (v, s) = {
        let g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        (g.version, g.services.clone())
    };
    let views: BTreeMap<&String, Vec<MockInstanceView<'_>>> = s
        .iter()
        .map(|(k, list)| (k, list.iter().map(MockInstance::as_view).collect()))
        .collect();
    (
        StatusCode::OK,
        Json(json!({ "index": v, "services": views })),
    )
        .into_response()
}

// ============================================================================
// 2. MockConfigServer（供 velox-client 隔离 E2E + velox-mesh 预留契约桩）
// ============================================================================

#[derive(Default)]
struct ConfigInner {
    revision: u64,
    data: BTreeMap<String, BTreeMap<String, Value>>,
    unavailable: bool,
    fail_429_remaining: usize,
    status_override: Option<(StatusCode, String)>,
    delay: Duration,
    recorded: Vec<RecordedRequest>,
}

/// `MockConfigServer` 控制句柄。
pub struct MockConfigControl {
    inner: Mutex<ConfigInner>,
    change_tx: watch::Sender<(u64, Option<String>)>,
    requests: AtomicUsize,
}

impl MockConfigControl {
    fn new() -> Arc<Self> {
        let (change_tx, _rx) = watch::channel((0u64, None));
        Arc::new(Self {
            inner: Mutex::new(ConfigInner::default()),
            change_tx,
            requests: AtomicUsize::new(0),
        })
    }

    pub fn set_value(&self, namespace: &str, key: &str, value: Value) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.data
            .entry(namespace.to_string())
            .or_default()
            .insert(key.to_string(), value);
        g.revision += 1;
        let rev = g.revision;
        self.change_tx
            .send_replace((rev, Some(namespace.to_string())));
    }

    /// 删除指定配置项；若实际删除则递增 `revision` 并唤醒挂起中的 watch，返回 `true`。
    pub fn remove(&self, namespace: &str, key: &str) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let removed = g
            .data
            .get_mut(namespace)
            .and_then(|m| m.remove(key))
            .is_some();
        if let Some(m) = g.data.get(namespace) {
            if m.is_empty() {
                g.data.remove(namespace);
            }
        }
        if removed {
            g.revision += 1;
            let rev = g.revision;
            self.change_tx
                .send_replace((rev, Some(namespace.to_string())));
        }
        removed
    }

    pub fn remove_key(&self, namespace: &str, key: &str) {
        let _ = self.remove(namespace, key);
    }

    /// 注入控制面整体不可用（为 true 时包含 watch 在内的接口返回 503 `service_unavailable`）。
    pub fn set_unavailable(&self, unavailable: bool) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.unavailable = unavailable;
        if unavailable {
            self.change_tx.send_modify(|_| {});
        }
    }

    /// 返回当前全局配置单调递增版本号。
    pub fn current_revision(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .revision
    }

    /// 让后续 `n` 次业务请求返回 429 `too_many_requests`（含 `Retry-After: 1`）。
    pub fn fail_next_429(&self, n: usize) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fail_429_remaining = n;
    }

    /// 覆盖所有业务响应（如注入 503 / 非 JSON `UnknownResponse`）。
    pub fn set_status_override(&self, override_resp: Option<(StatusCode, String)>) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status_override = override_resp;
    }

    pub fn set_delay(&self, delay: Duration) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).delay = delay;
    }

    pub fn request_count(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recorded
            .clone()
    }

    fn record(&self, method: &Method, uri: &Uri, headers: &HeaderMap, body: &[u8]) {
        self.requests.fetch_add(1, Ordering::SeqCst);
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recorded
            .push(RecordedRequest {
                method: method.as_str().to_string(),
                path: uri.path().to_string(),
                query: uri.query().map(str::to_string),
                headers: headers_to_map(headers),
                body: body.to_vec(),
            });
    }
}

/// 本地 Mock Config Server（Drop 自动关闭）。
pub struct MockConfigServer {
    base_url: String,
    port: u16,
    control: Arc<MockConfigControl>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl MockConfigServer {
    pub async fn start() -> Self {
        let control = MockConfigControl::new();
        let router = Router::new()
            .route("/healthz", get(cfg_healthz))
            .route("/api/v1/config", get(cfg_list_namespaces))
            .route("/api/v1/config/watch", get(cfg_watch))
            .route("/api/v1/config/{namespace}", get(cfg_list_namespace))
            .route(
                "/api/v1/config/{namespace}/{key}",
                get(cfg_get_key).put(cfg_put_key).delete(cfg_delete_key),
            )
            .with_state(Arc::clone(&control));
        let (base_url, port, shutdown) = spawn_axum(router).await;
        Self {
            base_url,
            port,
            control,
            shutdown: Some(shutdown),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn control(&self) -> &Arc<MockConfigControl> {
        &self.control
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for MockConfigServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn cfg_unavailable_response() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "code": "service_unavailable",
            "message": "mock config unavailable"
        })),
    )
        .into_response()
}

async fn cfg_check_fault(ctrl: &MockConfigControl) -> Option<Response> {
    let (delay, unavailable, override_resp, hit_429) = {
        let mut g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        let hit_429 = if !g.unavailable && g.status_override.is_none() && g.fail_429_remaining > 0 {
            g.fail_429_remaining -= 1;
            true
        } else {
            false
        };
        (g.delay, g.unavailable, g.status_override.clone(), hit_429)
    };
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    if let Some((status, body)) = override_resp {
        return Some((status, body).into_response());
    }
    if unavailable {
        return Some(cfg_unavailable_response());
    }
    if hit_429 {
        return Some(
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(axum::http::header::RETRY_AFTER, "1")],
                Json(json!({
                    "code": "too_many_requests",
                    "message": "并发请求已达上限 10，请稍后重试"
                })),
            )
                .into_response(),
        );
    }
    None
}

async fn cfg_healthz(
    State(ctrl): State<Arc<MockConfigControl>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    let unavailable = ctrl
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .unavailable;
    if unavailable {
        return cfg_unavailable_response();
    }
    (
        StatusCode::OK,
        Json(json!({ "status": "ok", "service": "velox-config" })),
    )
        .into_response()
}

async fn cfg_list_namespaces(
    State(ctrl): State<Arc<MockConfigControl>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    if let Some(err) = cfg_check_fault(&ctrl).await {
        return err;
    }
    let names: Vec<String> = ctrl
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .data
        .keys()
        .cloned()
        .collect();
    (StatusCode::OK, Json(names)).into_response()
}

async fn cfg_list_namespace(
    State(ctrl): State<Arc<MockConfigControl>>,
    Path(namespace): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    if let Some(err) = cfg_check_fault(&ctrl).await {
        return err;
    }
    let found = ctrl
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .data
        .get(&namespace)
        .cloned();
    match found {
        Some(map) => (StatusCode::OK, Json(map)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "code": "config_not_found",
                "message": format!("config '*' not found in namespace '{namespace}'")
            })),
        )
            .into_response(),
    }
}

async fn cfg_get_key(
    State(ctrl): State<Arc<MockConfigControl>>,
    Path((namespace, key)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    if let Some(err) = cfg_check_fault(&ctrl).await {
        return err;
    }
    let found = ctrl
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .data
        .get(&namespace)
        .and_then(|m| m.get(&key))
        .cloned();
    match found {
        Some(v) => (StatusCode::OK, Json(v)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "code": "config_not_found",
                "message": format!("config '{key}' not found in namespace '{namespace}'")
            })),
        )
            .into_response(),
    }
}

async fn cfg_put_key(
    State(ctrl): State<Arc<MockConfigControl>>,
    Path((namespace, key)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    ctrl.record(&method, &uri, &headers, &body);
    if let Some(err) = cfg_check_fault(&ctrl).await {
        return err;
    }
    let val: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "code": "invalid_parameter", "message": e.to_string() })),
            )
                .into_response();
        }
    };
    ctrl.set_value(&namespace, &key, val);
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

async fn cfg_delete_key(
    State(ctrl): State<Arc<MockConfigControl>>,
    Path((namespace, key)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    if let Some(err) = cfg_check_fault(&ctrl).await {
        return err;
    }
    if ctrl.remove(&namespace, &key) {
        (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({
                "code": "config_not_found",
                "message": format!("config '{key}' not found in namespace '{namespace}'")
            })),
        )
            .into_response()
    }
}

#[derive(Deserialize)]
struct CfgWatchQuery {
    namespace: Option<String>,
    revision: Option<u64>,
    timeout_secs: Option<u64>,
}

async fn cfg_watch(
    State(ctrl): State<Arc<MockConfigControl>>,
    params: Result<Query<CfgWatchQuery>, QueryRejection>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    ctrl.record(&method, &uri, &headers, &[]);
    if let Some(err) = cfg_check_fault(&ctrl).await {
        return err;
    }
    let Query(q) = match params {
        Ok(q) => q,
        Err(rej) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "code": "invalid_parameter",
                    "message": format!("query 参数解析失败：{rej}")
                })),
            )
                .into_response();
        }
    };
    let timeout_secs = match q.timeout_secs {
        None => 30,
        Some(0) | Some(301..) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "code": "invalid_parameter",
                    "message": format!("invalid timeout_secs={:?}", q.timeout_secs)
                })),
            )
                .into_response();
        }
        Some(t) => t,
    };

    // 先订阅再读 revision，杜绝读后变、通道漏通知竞态窗口
    let mut rx = ctrl.change_tx.subscribe();
    let (cur_rev, unavailable) = {
        let g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        (g.revision, g.unavailable)
    };
    if unavailable {
        return cfg_unavailable_response();
    }

    if q.revision == Some(cur_rev) {
        let mut watch_rev = cur_rev;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        loop {
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let unavailable = ctrl
                        .inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .unavailable;
                    if unavailable {
                        return cfg_unavailable_response();
                    }
                    let (rev, changed_ns) = rx.borrow_and_update().clone();
                    if rev != watch_rev {
                        let matched = match q.namespace.as_deref() {
                            None => true,
                            Some(target) => changed_ns.as_deref() == Some(target),
                        };
                        if matched {
                            break;
                        }
                        watch_rev = rev;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    break;
                }
            }
        }
    }

    let body = {
        let g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.unavailable {
            return cfg_unavailable_response();
        }
        let revision = g.revision;
        match q.namespace {
            Some(ns) => {
                let items = g.data.get(&ns).cloned().unwrap_or_default();
                json!({
                    "revision": revision,
                    "namespace": ns,
                    "items": items,
                })
            }
            None => json!({
                "revision": revision,
                "namespaces": g.data,
            }),
        }
    };
    (StatusCode::OK, Json(body)).into_response()
}

// ============================================================================
// 3. MockMeshServer（供 velox-client 隔离 E2E）
// ============================================================================

#[derive(Clone)]
pub struct MockResponseSpec {
    pub status: StatusCode,
    pub content_type: String,
    pub body: String,
    pub delay: Duration,
}

impl Default for MockResponseSpec {
    fn default() -> Self {
        Self {
            status: StatusCode::OK,
            content_type: "application/json".to_string(),
            body: r#"{"ok":true}"#.to_string(),
            delay: Duration::ZERO,
        }
    }
}

#[derive(Default)]
struct MeshInner {
    default_resp: MockResponseSpec,
    per_service: HashMap<String, MockResponseSpec>,
    recorded: Vec<RecordedRequest>,
}

/// `MockMeshServer` 控制句柄。
pub struct MockMeshControl {
    inner: Mutex<MeshInner>,
    requests: AtomicUsize,
}

impl MockMeshControl {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(MeshInner::default()),
            requests: AtomicUsize::new(0),
        })
    }

    pub fn set_service_response(&self, service: &str, spec: MockResponseSpec) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .per_service
            .insert(service.to_string(), spec);
    }

    pub fn set_default_response(&self, spec: MockResponseSpec) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .default_resp = spec;
    }

    pub fn request_count(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recorded
            .clone()
    }
}

/// 本地 Mock Mesh Server（Drop 自动关闭）。
pub struct MockMeshServer {
    base_url: String,
    port: u16,
    control: Arc<MockMeshControl>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl MockMeshServer {
    pub async fn start() -> Self {
        let control = MockMeshControl::new();
        let router = Router::new()
            .route(
                "/healthz",
                get(|| async { Json(json!({ "status": "ok", "service": "velox-mesh" })) }),
            )
            .route("/proxy/{service}", any(mesh_proxy_root))
            .route("/proxy/{service}/{*rest}", any(mesh_proxy_rest))
            .with_state(Arc::clone(&control));
        let (base_url, port, shutdown) = spawn_axum(router).await;
        Self {
            base_url,
            port,
            control,
            shutdown: Some(shutdown),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn control(&self) -> &Arc<MockMeshControl> {
        &self.control
    }
}

impl Drop for MockMeshServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

async fn mesh_proxy_root(
    State(ctrl): State<Arc<MockMeshControl>>,
    Path(service): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    mesh_handle(ctrl, service, method, uri, headers, body).await
}

async fn mesh_proxy_rest(
    State(ctrl): State<Arc<MockMeshControl>>,
    Path((service, _rest)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    mesh_handle(ctrl, service, method, uri, headers, body).await
}

async fn mesh_handle(
    ctrl: Arc<MockMeshControl>,
    service: String,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    ctrl.requests.fetch_add(1, Ordering::SeqCst);
    let spec = {
        let mut g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.recorded.push(RecordedRequest {
            method: method.as_str().to_string(),
            path: uri.path().to_string(),
            query: uri.query().map(str::to_string),
            headers: headers_to_map(&headers),
            body: body.to_vec(),
        });
        g.per_service
            .get(&service)
            .cloned()
            .unwrap_or_else(|| g.default_resp.clone())
    };
    if !spec.delay.is_zero() {
        tokio::time::sleep(spec.delay).await;
    }
    (
        spec.status,
        [(axum::http::header::CONTENT_TYPE, spec.content_type)],
        spec.body,
    )
        .into_response()
}

// ============================================================================
// 4. MockUpstreamServer（供 velox-mesh 数据面代理/探测/超时/负载均衡隔离 E2E）
// ============================================================================

struct UpstreamInner {
    tag: String,
    delay: Duration,
    status_override: Option<(StatusCode, String, String)>,
    recorded: Vec<RecordedRequest>,
}

/// `MockUpstreamServer` 控制句柄。
pub struct MockUpstreamControl {
    inner: Mutex<UpstreamInner>,
    requests: AtomicUsize,
    fail_500: AtomicBool,
}

impl MockUpstreamControl {
    fn new(tag: &str) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(UpstreamInner {
                tag: tag.to_string(),
                delay: Duration::ZERO,
                status_override: None,
                recorded: Vec::new(),
            }),
            requests: AtomicUsize::new(0),
            fail_500: AtomicBool::new(false),
        })
    }

    pub fn request_count(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    pub fn set_delay(&self, delay: Duration) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).delay = delay;
    }

    pub fn set_fail_500(&self, fail: bool) {
        self.fail_500.store(fail, Ordering::SeqCst);
    }

    pub fn set_response_override(&self, spec: Option<(StatusCode, String, String)>) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status_override = spec;
    }

    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recorded
            .clone()
    }
}

/// 本地 HTTP/1.1 Mock 业务上游（Drop 自动关闭）。
pub struct MockUpstreamServer {
    address: String,
    port: u16,
    control: Arc<MockUpstreamControl>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl MockUpstreamServer {
    pub async fn start(tag: &str) -> Self {
        let control = MockUpstreamControl::new(tag);
        let router = Router::new()
            .route("/", any(upstream_handler))
            .route("/{*rest}", any(upstream_handler))
            .with_state(Arc::clone(&control));
        let (_base_url, port, shutdown) = spawn_axum(router).await;
        Self {
            address: "127.0.0.1".to_string(),
            port,
            control,
            shutdown: Some(shutdown),
        }
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn control(&self) -> &Arc<MockUpstreamControl> {
        &self.control
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for MockUpstreamServer {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn upstream_handler(
    State(ctrl): State<Arc<MockUpstreamControl>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    ctrl.requests.fetch_add(1, Ordering::SeqCst);
    let (tag, delay, override_resp) = {
        let mut g = ctrl.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.recorded.push(RecordedRequest {
            method: method.as_str().to_string(),
            path: uri.path().to_string(),
            query: uri.query().map(str::to_string),
            headers: headers_to_map(&headers),
            body: body.to_vec(),
        });
        (g.tag.clone(), g.delay, g.status_override.clone())
    };
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    if ctrl.fail_500.load(Ordering::SeqCst) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "code": "upstream_error", "message": "mock upstream 500" })),
        )
            .into_response();
    }
    if let Some((status, content_type, resp_body)) = override_resp {
        return (
            status,
            [(axum::http::header::CONTENT_TYPE, content_type)],
            resp_body,
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "tag": tag,
            "method": method.as_str(),
            "path": uri.path(),
            "query": uri.query(),
            "body": String::from_utf8_lossy(&body),
        })),
    )
        .into_response()
}
