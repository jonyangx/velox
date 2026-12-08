//! HTTP 层：inbound 数据面 + admin 管理面（协议转换，不含业务逻辑）。

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::routing::{any, get, post};
use axum::{Json, Router};
use serde_json::json;

use crate::plugins::AdminError;
use crate::proxy;
use crate::{MeshRuntime, MeshState};

/// 数据面路由（既有入口兼容形态）：`Arc<MeshState>` → 默认注册表（仅 h1）包装。
///
/// 既有测试（proxy_compat/probe 红线零 diff）经此入口走**同一**插件化转发管线
/// （默认配置 = 零回归形态）；无 h1 硬编码旁路（AC-1 双重成立）。
pub fn inbound_router(state: Arc<MeshState>) -> Router {
    plugin_inbound_router(MeshRuntime::legacy_default(state))
}

/// 数据面路由（插件化形态，002）：serve.rs 逐连接协商 + 管理面共用。
/// 严禁在数据面暴露 `/metrics`（006 仅限管理面 `:8101/metrics`）。
pub fn plugin_inbound_router(rt: Arc<MeshRuntime>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/proxy/{service}", any(proxy::proxy_root))
        .route("/proxy/{service}/{*rest}", any(proxy::proxy_rest))
        .with_state(rt)
        .layer(axum::middleware::from_fn(mesh_trace_middleware))
}

/// 管理面路由：运维查询、插件启停（002）、保护态势观测/复位（005）与 Prometheus `/metrics`（006），仅绑定本机地址。
/// 兼容入口：默认关闭鉴权（零回归），委托 [`admin_router_with_auth`]。
pub fn admin_router(rt: Arc<MeshRuntime>) -> Router {
    admin_router_with_auth(rt, velox_common::AuthGuard::disabled())
}

/// 管理面路由（带统一 API Token 鉴权中间件，009）：
/// `auth_middleware` 挂在 `mesh_trace_middleware` 之内，确保 401 响应同样携带 `traceparent`/`x-request-id`
/// 且拒绝日志自动关联 `trace_id`。
pub fn admin_router_with_auth(rt: Arc<MeshRuntime>, auth: velox_common::AuthGuard) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/metrics", get(metrics_handler))
        .route("/api/v1/mesh/routes", get(routes))
        .route("/api/v1/mesh/status", get(status))
        .route("/api/v1/mesh/plugins", get(plugins))
        .route("/api/v1/mesh/plugins/{name}/enable", post(plugin_enable))
        .route("/api/v1/mesh/plugins/{name}/disable", post(plugin_disable))
        .route("/api/v1/mesh/protection", get(protection_status))
        .route(
            "/api/v1/mesh/protection/{service}/reset",
            post(protection_reset),
        )
        .with_state(rt)
        .layer(axum::middleware::from_fn(move |req, next| {
            velox_common::auth::auth_middleware(auth.clone(), req, next)
        }))
        .layer(axum::middleware::from_fn(mesh_trace_middleware))
}

async fn mesh_trace_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    velox_common::trace::trace_middleware("velox-mesh", req, next).await
}

async fn metrics_handler(State(rt): State<Arc<MeshRuntime>>) -> axum::response::Response {
    rt.metrics.http_response()
}

async fn healthz() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok", "service": "velox-mesh" }))
}

async fn routes(State(rt): State<Arc<MeshRuntime>>) -> Json<serde_json::Value> {
    let snapshot = rt.mesh.discovery.snapshot();
    Json(json!({
        "snapshot_age_secs": snapshot.age_secs(),
        "services": snapshot.services,
    }))
}

async fn status(State(rt): State<Arc<MeshRuntime>>) -> Json<serde_json::Value> {
    let snapshot = rt.mesh.discovery.snapshot();
    let ws = rt.mesh.discovery.watch_status();
    let cs = rt.policy_sync.status();
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_secs": rt.mesh.started_at.elapsed().as_secs(),
        "registry_endpoint": rt.mesh.discovery.endpoint(),
        "snapshot_age_secs": snapshot.age_secs(),
        "service_count": snapshot.service_count(),
        "instance_count": snapshot.instance_count(),
        "discovery_mode": ws.discovery_mode,
        "watch_state": ws.state.as_str(),
        "watch_index": ws.index,
        "config_sync_state": cs.state.as_str(),
        "config_revision": cs.revision,
        "config_last_error": cs.last_error,
    }))
}

/// 保护态势全量快照（005 FR-8）：默认 LB 策略与各服务限流/熔断/重试/异常摘除状态。
async fn protection_status(
    State(rt): State<Arc<MeshRuntime>>,
) -> Json<crate::protection::ProtectionSnapshotView> {
    Json(rt.protection.snapshot_view())
}

/// 保护状态人工复位逃生门（005 FR-8）：将目标服务熔断置回 Closed 并清空异常摘除表（幂等）。
async fn protection_reset(
    State(rt): State<Arc<MeshRuntime>>,
    Path(service): Path<String>,
) -> Json<crate::protection::ResetResult> {
    Json(rt.protection.reset_service(&service))
}

/// 插件清单（FR-12/AC-1/AC-12）：已注册插件与状态（含未启用者），字段全 snake_case。
async fn plugins(State(rt): State<Arc<MeshRuntime>>) -> Json<serde_json::Value> {
    Json(json!({ "plugins": rt.plugins.snapshot() }))
}

/// 启用插件（D-2 触发通道；§4.7.1）：200 `{name,state}`；404/409/500 见 AdminError。
async fn plugin_enable(
    State(rt): State<Arc<MeshRuntime>>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, AdminError> {
    let state = rt.plugins.enable(&name)?;
    Ok(Json(json!({ "name": name, "state": state.as_str() })))
}

/// 停用插件（§4.7.1）：进入 Draining（窗口 = `drain_timeout_secs`），
/// 存量排空完成后清单自动转 `disabled`。
async fn plugin_disable(
    State(rt): State<Arc<MeshRuntime>>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, AdminError> {
    let state = rt.plugins.disable(&name, rt.plugins.drain_timeout())?;
    Ok(Json(json!({ "name": name, "state": state.as_str() })))
}

/// AdminError → HTTP 错误契约（§4.7.1 表）：404 plugin_not_found /
/// 409 plugin_draining / 500 plugin_start_failed（snake_case code + message）。
impl IntoResponse for AdminError {
    fn into_response(self) -> axum::response::Response {
        use axum::http::StatusCode;
        let (status, code, message) = match &self {
            AdminError::NotFound(name) => (
                StatusCode::NOT_FOUND,
                "plugin_not_found",
                format!("未知插件 '{name}'"),
            ),
            AdminError::Draining(name) => (
                StatusCode::CONFLICT,
                "plugin_draining",
                format!("插件 '{name}' drain 进行中，等待完成后再启用"),
            ),
            AdminError::StartFailed(name, reason) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "plugin_start_failed",
                format!("插件 '{name}' 启用失败：{reason}"),
            ),
        };
        (status, Json(json!({ "code": code, "message": message }))).into_response()
    }
}
