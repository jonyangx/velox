//! HTTP 层：协议转换，不含业务逻辑（见开发规范第 2 节）。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, Request, State};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use velox_common::metrics::{status_class, MetricsRegistry};
use velox_common::AuthGuard;

use crate::error::AppError;
use crate::limit::{self, ConcurrencyLimit};
use crate::store::{RollbackResult, Store, StoreError};

/// watch 超时缺省值（秒）
pub const WATCH_TIMEOUT_DEFAULT_SECS: u64 = 30;
/// watch 超时上限（秒；0 与 >300 返 400 invalid_parameter）
pub const WATCH_TIMEOUT_MAX_SECS: u64 = 300;
/// history 查询缺省条数
pub const HISTORY_LIMIT_DEFAULT: usize = 20;
/// history 查询上限条数（0 与 >200 返 400 invalid_parameter）
pub const HISTORY_LIMIT_MAX: usize = 200;

const METRIC_WATCH_ACTIVE: &str = "velox_config_watch_active_connections";
const METRIC_WATCH_ACTIVE_HELP: &str = "Current number of active long-polling watch connections";

/// 挂入 Router Extension 的关停信号接收端（避免与其他 watch::Receiver<bool> 类型冲突）。
#[derive(Clone)]
struct ShutdownSignal(tokio::sync::watch::Receiver<bool>);

/// 挂起 watch 连接数的 RAII 守卫：进入等待 +1，唤醒/超时/关停/客户端提前断开时精确 -1。
struct WatchActiveGuard {
    metrics: Arc<MetricsRegistry>,
}

impl WatchActiveGuard {
    fn enter(metrics: Arc<MetricsRegistry>) -> Self {
        metrics.add_gauge(METRIC_WATCH_ACTIVE, METRIC_WATCH_ACTIVE_HELP, &[], 1);
        Self { metrics }
    }
}

impl Drop for WatchActiveGuard {
    fn drop(&mut self) {
        self.metrics
            .add_gauge(METRIC_WATCH_ACTIVE, METRIC_WATCH_ACTIVE_HELP, &[], -1);
    }
}

/// 仅给业务路由挂限流层。`Router::route_layer` 语义（axum 0.8.9 源码实证，
/// 见 `path_router.rs:311-341` 与 `method_routing.rs:967-993`）：
/// - 路径未命中（404）不执行本层中间件，不占名额；
/// - 路径命中但方法不匹配（405）会先经过本层（层包住整个 MethodRouter，含其 405 回退）：
///   饱和时被限流层以 429 拒绝（不产生 405），未饱和时短暂占用名额后由 MethodRouter
///   返回 405 并立即归还——不超卖、无存储访问，与 FR-2"覆盖业务路由"口径一致。
///
/// healthz 豁免（Q1）由结构保证：它注册在该层之外，业务池饱和时探针不受影响，
/// 且不为探针放宽业务上限（单一信号量，无第二名额池）。
pub fn limit_routes<S>(limit: ConcurrencyLimit, routes: Router<S>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    routes.route_layer(middleware::from_fn_with_state(limit, limit::guard))
}

/// 为路由附加可观测性能力：在限流层之外注册 `GET /metrics`（与 `/healthz` 同级豁免 429），
/// 并挂载 HTTP RED 指标中间件与 W3C `traceparent` / `x-request-id` 中间件（默认关闭鉴权）。
pub fn with_observability<S>(
    routes: Router<S>,
    store: &Arc<Store>,
    limit: ConcurrencyLimit,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    with_observability_and_auth(routes, store, limit, AuthGuard::disabled())
}

/// 内部装配：在限流层之外注册 `GET /metrics`，并按“鉴权 → HTTP RED 指标 → trace 中间件（最外层）”
/// 叠层，确保：
/// - 未授权请求在进入 `limit_routes` 之前直接 401，不消耗并发信号量、不污染 429 计数；
/// - `protect_reads = true` 时 `/metrics` 同样受鉴权保护，`/healthz` 始终豁免；
/// - 401 响应仍携带 `traceparent`/`x-request-id` 并记入 HTTP RED `4xx` 指标。
fn with_observability_and_auth<S>(
    routes: Router<S>,
    store: &Arc<Store>,
    limit: ConcurrencyLimit,
    auth: AuthGuard,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let metrics = MetricsRegistry::new();
    metrics.set_gauge(METRIC_WATCH_ACTIVE, METRIC_WATCH_ACTIVE_HELP, &[], 0);
    let weak_store = Arc::downgrade(store);
    metrics.register_collector(move |dyn_metrics| {
        dyn_metrics.counter(
            "velox_config_rate_limited_total",
            "Total requests rejected by instance concurrency limit",
            &[],
            limit.rejected_total(),
        );
        if let Some(store) = weak_store.upgrade() {
            let stats = store.metrics_stats();
            dyn_metrics.counter(
                "velox_config_cache_hits_total",
                "Total config namespace read cache hits",
                &[],
                stats.cache_hits,
            );
            dyn_metrics.counter(
                "velox_config_cache_misses_total",
                "Total config namespace read cache misses",
                &[],
                stats.cache_misses,
            );
            dyn_metrics.counter(
                "velox_config_db_errors_total",
                "Total SQLite/IO storage errors in config store",
                &[],
                stats.db_errors,
            );
        }
    });

    let metrics_for_route = Arc::clone(&metrics);
    routes
        .route(
            "/metrics",
            get(move || {
                let metrics = Arc::clone(&metrics_for_route);
                async move { metrics.http_response() }
            }),
        )
        .layer(Extension(Arc::clone(&metrics)))
        .layer(middleware::from_fn(move |req, next| {
            velox_common::auth::auth_middleware(auth.clone(), req, next)
        }))
        .layer(middleware::from_fn_with_state(
            metrics,
            http_metrics_middleware,
        ))
        .layer(middleware::from_fn(|req, next| {
            velox_common::trace::trace_middleware("velox-config", req, next)
        }))
}

/// 签名保持兼容：委托 [`router_with_shutdown`] 并通过 `Extension` 持有永不触发的发送端，
/// 防止通道关闭导致 watch 误判进入关停流程。
pub fn router(store: Arc<Store>, max_concurrent_requests: usize) -> Router {
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    router_with_shutdown(store, max_concurrent_requests, shutdown_rx)
        .layer(Extension(Arc::new(shutdown_tx)))
}

/// 带优雅关停通道的生产路由装配（关停时立即唤醒全部挂起中的 watch 请求）；默认关闭鉴权。
pub fn router_with_shutdown(
    store: Arc<Store>,
    max_concurrent_requests: usize,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> Router {
    router_with_shutdown_and_auth(
        store,
        max_concurrent_requests,
        shutdown,
        AuthGuard::disabled(),
    )
}

/// 带优雅关停通道与 API Token 鉴权的生产路由装配。
///
/// 叠层顺序（由内到外）：`limit_routes` → `auth_middleware` → HTTP RED 指标与 `trace_middleware`。
pub fn router_with_shutdown_and_auth(
    store: Arc<Store>,
    max_concurrent_requests: usize,
    shutdown: tokio::sync::watch::Receiver<bool>,
    auth: AuthGuard,
) -> Router {
    router_with_limit_shutdown_and_auth(
        store,
        ConcurrencyLimit::new(max_concurrent_requests),
        shutdown,
        auth,
    )
}

/// 暴露并发限流句柄的路由装配（供隔离 E2E 共享同一限流池做确定性饱和测试）；默认关闭鉴权。
pub fn router_with_limit_and_shutdown(
    store: Arc<Store>,
    limit: ConcurrencyLimit,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> Router {
    router_with_limit_shutdown_and_auth(store, limit, shutdown, AuthGuard::disabled())
}

fn router_with_limit_shutdown_and_auth(
    store: Arc<Store>,
    limit: ConcurrencyLimit,
    shutdown: tokio::sync::watch::Receiver<bool>,
    auth: AuthGuard,
) -> Router {
    let routes = limit_routes(
        limit.clone(),
        Router::new()
            .route("/api/v1/config/{namespace}/{key}/history", get(get_history))
            .route(
                "/api/v1/config/{namespace}/{key}/rollback",
                post(rollback_item),
            )
            .route(
                "/api/v1/config/{namespace}/{key}",
                get(get_item).put(put_item).delete(delete_item),
            )
            .route("/api/v1/config/{namespace}", get(list_namespace))
            .route("/api/v1/config", get(list_namespaces)),
    )
    .route("/api/v1/config/watch", get(watch)) // 独立于短请求并发限流池
    .route("/healthz", get(healthz)); // 豁免限流（Q1 默认方案）

    with_observability_and_auth(routes, &store, limit, auth)
        .layer(Extension(ShutdownSignal(shutdown)))
        .with_state(store)
}

/// 低基数端点归类（严禁将 namespace / key 原始路径写入 Prometheus 标签）。
fn classify_endpoint(path: &str) -> &'static str {
    match path {
        "/healthz" => "healthz",
        "/metrics" => "metrics",
        "/api/v1/config" => "namespaces",
        "/api/v1/config/watch" => "watch",
        _ => {
            if let Some(rest) = path.strip_prefix("/api/v1/config/") {
                let mut segs = rest.split('/');
                match (segs.next(), segs.next(), segs.next(), segs.next()) {
                    (Some(ns), None, None, None) if !ns.is_empty() => "namespace",
                    (Some(ns), Some(key), None, None) if !ns.is_empty() && !key.is_empty() => {
                        "item"
                    }
                    (Some(ns), Some(key), Some("history"), None)
                        if !ns.is_empty() && !key.is_empty() =>
                    {
                        "history"
                    }
                    (Some(ns), Some(key), Some("rollback"), None)
                        if !ns.is_empty() && !key.is_empty() =>
                    {
                        "rollback"
                    }
                    _ => "other",
                }
            } else {
                "other"
            }
        }
    }
}

async fn http_metrics_middleware(
    State(metrics): State<Arc<MetricsRegistry>>,
    req: Request,
    next: Next,
) -> Response {
    let endpoint = classify_endpoint(req.uri().path());
    let started = Instant::now();
    let resp = next.run(req).await;
    let status = status_class(resp.status().as_u16());
    metrics.inc_counter(
        "velox_config_http_requests_total",
        "Total HTTP requests handled by velox-config",
        &[("endpoint", endpoint), ("status_class", status)],
        1,
    );
    metrics.observe_histogram(
        "velox_config_http_request_duration_seconds",
        "HTTP request latency in seconds for velox-config",
        &[("endpoint", endpoint)],
        started.elapsed().as_secs_f64(),
    );
    resp
}

async fn healthz() -> Json<Value> {
    Json(json!({ "status": "ok", "service": "velox-config" }))
}

async fn get_item(
    State(store): State<Arc<Store>>,
    Path((namespace, key)): Path<(String, String)>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(store.get(&namespace, &key).await?))
}

async fn put_item(
    State(store): State<Arc<Store>>,
    Path((namespace, key)): Path<(String, String)>,
    Json(value): Json<Value>,
) -> Result<Json<Value>, AppError> {
    store.put(&namespace, &key, value).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_item(
    State(store): State<Arc<Store>>,
    Path((namespace, key)): Path<(String, String)>,
) -> Result<Json<Value>, AppError> {
    let removed = store.delete(&namespace, &key).await?;
    if removed {
        Ok(Json(json!({ "ok": true })))
    } else {
        // 与 get 语义对齐：删除不存在的项报 404
        Err(AppError::from(StoreError::NotFound { namespace, key }))
    }
}

async fn list_namespace(
    State(store): State<Arc<Store>>,
    Path(namespace): Path<String>,
) -> Result<Json<BTreeMap<String, Value>>, AppError> {
    let items = store.list(&namespace).await?.ok_or_else(|| {
        AppError::from(StoreError::NotFound {
            namespace: namespace.clone(),
            key: "*".to_string(),
        })
    })?;
    Ok(Json(items))
}

async fn list_namespaces(State(store): State<Arc<Store>>) -> Result<Json<Vec<String>>, AppError> {
    Ok(Json(store.list_namespaces().await?))
}

#[derive(Debug, Deserialize)]
struct WatchQuery {
    namespace: Option<String>,
    revision: Option<u64>,
    timeout_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct HistoryQuery {
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct RollbackRequest {
    revision: u64,
}

fn resolve_timeout_secs(raw: Option<u64>) -> Result<u64, String> {
    match raw {
        None => Ok(WATCH_TIMEOUT_DEFAULT_SECS),
        Some(0) => Err(format!(
            "timeout_secs=0（要求 1..={WATCH_TIMEOUT_MAX_SECS}）"
        )),
        Some(t) if t > WATCH_TIMEOUT_MAX_SECS => Err(format!(
            "timeout_secs={t}（要求 1..={WATCH_TIMEOUT_MAX_SECS}）"
        )),
        Some(t) => Ok(t),
    }
}

fn resolve_history_limit(raw: Option<usize>) -> Result<usize, String> {
    match raw {
        None => Ok(HISTORY_LIMIT_DEFAULT),
        Some(0) => Err(format!("limit=0（要求 1..={HISTORY_LIMIT_MAX}）")),
        Some(n) if n > HISTORY_LIMIT_MAX => {
            Err(format!("limit={n}（要求 1..={HISTORY_LIMIT_MAX}）"))
        }
        Some(n) => Ok(n),
    }
}

async fn watch(
    State(store): State<Arc<Store>>,
    Extension(metrics): Extension<Arc<MetricsRegistry>>,
    Extension(shutdown_signal): Extension<ShutdownSignal>,
    params: Result<Query<WatchQuery>, QueryRejection>,
) -> Result<Json<Value>, AppError> {
    let Query(q) =
        params.map_err(|rej| AppError::invalid_param(format!("query 参数解析失败：{rej}")))?;
    let timeout_secs = resolve_timeout_secs(q.timeout_secs).map_err(AppError::invalid_param)?;
    if let Some(ref ns) = q.namespace {
        if !Store::is_valid_namespace(ns) {
            return Err(AppError::from(StoreError::InvalidNamespace(ns.clone())));
        }
    }

    // 先订阅再读 revision，杜绝读后变、通道漏通知竞态窗口
    let mut rx = store.subscribe();
    let cur_rev = store.current_revision();
    let mut shutdown = shutdown_signal.0.clone();

    if q.revision == Some(cur_rev) && !*shutdown.borrow_and_update() {
        let mut watch_rev = cur_rev;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        let active_guard = WatchActiveGuard::enter(metrics);
        loop {
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let change = rx.borrow_and_update().clone();
                    if change.revision != watch_rev {
                        let matched = match q.namespace.as_deref() {
                            None => true,
                            Some(target) => change.namespace.as_deref() == Some(target),
                        };
                        if matched {
                            break;
                        }
                        watch_rev = change.revision;
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow_and_update() {
                        break;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    break;
                }
            }
        }
        drop(active_guard);
    }

    let revision = store.current_revision();
    match q.namespace {
        Some(ns) => {
            let items = store.list(&ns).await?.unwrap_or_default();
            Ok(Json(json!({
                "revision": revision,
                "namespace": ns,
                "items": items,
            })))
        }
        None => {
            let namespaces = store.all_snapshot().await?;
            Ok(Json(json!({
                "revision": revision,
                "namespaces": namespaces,
            })))
        }
    }
}

async fn get_history(
    State(store): State<Arc<Store>>,
    Path((namespace, key)): Path<(String, String)>,
    params: Result<Query<HistoryQuery>, QueryRejection>,
) -> Result<Json<Value>, AppError> {
    let Query(q) =
        params.map_err(|rej| AppError::invalid_param(format!("query 参数解析失败：{rej}")))?;
    let limit = resolve_history_limit(q.limit).map_err(AppError::invalid_param)?;
    let history = store.history(&namespace, &key, limit).await?;
    Ok(Json(json!({
        "namespace": namespace,
        "key": key,
        "history": history,
    })))
}

async fn rollback_item(
    State(store): State<Arc<Store>>,
    Path((namespace, key)): Path<(String, String)>,
    Json(req): Json<RollbackRequest>,
) -> Result<Json<RollbackResult>, AppError> {
    let result = store.rollback(&namespace, &key, req.revision).await?;
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{Request as HttpRequest, StatusCode};
    use tower::ServiceExt; // oneshot
    use uuid::Uuid;

    fn temp_store() -> Store {
        let dir = std::env::temp_dir().join(format!("velox-config-api-test-{}", Uuid::new_v4()));
        Store::open(dir, std::time::Duration::from_secs(300)).unwrap()
    }

    async fn body_json(res: axum::response::Response) -> Value {
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// 6.3 生产装配冒烟：正常 GET/PUT、healthz 豁免、未匹配路径 404（不经过限流层）。
    #[tokio::test]
    async fn smoke_router_assembly() {
        let store = Arc::new(temp_store());
        let app = router(store, 2);

        // healthz：200（豁免限流，结构保证）
        let res = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/healthz")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // PUT 业务路由：200
        let res = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("PUT")
                    .uri("/api/v1/config/ns-a/k1")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from("{\"v\":1}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // GET 业务路由：200
        let res = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/v1/config/ns-a/k1")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = body_json(res).await;
        assert_eq!(body["v"], 1);

        // 未匹配路径：404 正常返回，不占名额
        let res = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/nope")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn classify_endpoint_keeps_low_cardinality() {
        assert_eq!(classify_endpoint("/healthz"), "healthz");
        assert_eq!(classify_endpoint("/metrics"), "metrics");
        assert_eq!(classify_endpoint("/api/v1/config"), "namespaces");
        assert_eq!(classify_endpoint("/api/v1/config/watch"), "watch");
        assert_eq!(classify_endpoint("/api/v1/config/svc-a"), "namespace");
        assert_eq!(classify_endpoint("/api/v1/config/svc-a/key1"), "item");
        assert_eq!(
            classify_endpoint("/api/v1/config/svc-a/key1/history"),
            "history"
        );
        assert_eq!(
            classify_endpoint("/api/v1/config/svc-a/key1/rollback"),
            "rollback"
        );
        assert_eq!(classify_endpoint("/api/v1/config/"), "other");
        assert_eq!(classify_endpoint("/api/v1/config/svc-a/"), "other");
        assert_eq!(classify_endpoint("/api/v1/config/a/b/c"), "other");
        assert_eq!(
            classify_endpoint("/api/v1/config/a/b/history/extra"),
            "other"
        );
        assert_eq!(classify_endpoint("/nope"), "other");
    }

    #[test]
    fn resolve_watch_timeout_and_history_limit_bounds() {
        assert_eq!(resolve_timeout_secs(None).unwrap(), 30);
        assert_eq!(resolve_timeout_secs(Some(1)).unwrap(), 1);
        assert_eq!(resolve_timeout_secs(Some(300)).unwrap(), 300);
        assert!(resolve_timeout_secs(Some(0)).is_err());
        assert!(resolve_timeout_secs(Some(301)).is_err());

        assert_eq!(resolve_history_limit(None).unwrap(), 20);
        assert_eq!(resolve_history_limit(Some(1)).unwrap(), 1);
        assert_eq!(resolve_history_limit(Some(200)).unwrap(), 200);
        assert!(resolve_history_limit(Some(0)).is_err());
        assert!(resolve_history_limit(Some(201)).is_err());
    }

    #[tokio::test]
    async fn watch_and_history_reject_invalid_query_params() {
        let store = Arc::new(temp_store());
        let app = router(store, 2);

        for uri in [
            "/api/v1/config/watch?revision=abc",
            "/api/v1/config/watch?revision=-1",
            "/api/v1/config/watch?timeout_secs=0",
            "/api/v1/config/watch?timeout_secs=301",
            "/api/v1/config/watch?timeout_secs=abc",
            "/api/v1/config/ns-a/k1/history?limit=0",
            "/api/v1/config/ns-a/k1/history?limit=201",
            "/api/v1/config/ns-a/k1/history?limit=abc",
        ] {
            let res = app
                .clone()
                .oneshot(
                    HttpRequest::builder()
                        .uri(uri)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{uri}");
            let body = body_json(res).await;
            assert_eq!(body["code"], "invalid_parameter", "{uri}");
        }

        let res = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/v1/config/watch?namespace=bad$ns")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let body = body_json(res).await;
        assert_eq!(body["code"], "invalid_namespace");
    }

    /// 009-control-plane-auth：验证叠层顺序——`auth_middleware` 置于 `limit_routes` 之外、
    /// `http_metrics_middleware` 与 `trace_middleware` 之内：
    /// 未授权请求直接 401，不消耗并发信号量、不污染 429 计数，且 401 携带 `traceparent`/`x-request-id` 并记入 `4xx` 指标。
    #[tokio::test]
    async fn auth_layer_runs_outside_limit_and_inside_observability() {
        let store = Arc::new(temp_store());
        let limit = ConcurrencyLimit::new(1);
        let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let auth = AuthGuard::from_config(
            &velox_common::AuthConfig {
                enabled: true,
                tokens: vec!["tok-1".to_string()],
                protect_reads: false,
            },
            velox_common::AuthScope::WriteOnly,
        );
        let app = router_with_limit_shutdown_and_auth(store, limit.clone(), shutdown_rx, auth);

        let res = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("PUT")
                    .uri("/api/v1/config/ns-a/k1")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from("{\"v\":1}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            res.headers()
                .get("www-authenticate")
                .and_then(|v| v.to_str().ok()),
            Some("Bearer")
        );
        assert!(
            res.headers()
                .get(velox_common::trace::TRACEPARENT_HEADER)
                .is_some(),
            "401 响应应携带 traceparent"
        );
        assert!(
            res.headers()
                .get(velox_common::trace::REQUEST_ID_HEADER)
                .is_some(),
            "401 响应应携带 x-request-id"
        );
        let body = body_json(res).await;
        assert_eq!(body["code"], "unauthorized");
        assert_eq!(limit.rejected_total(), 0, "未授权 401 不得污染 429 计数");

        let metrics_res = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/metrics")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(metrics_res.status(), StatusCode::OK);
        let metrics_text = String::from_utf8(
            axum::body::to_bytes(metrics_res.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(
            metrics_text.contains(
                "velox_config_http_requests_total{endpoint=\"item\",status_class=\"4xx\"} 1"
            ),
            "401 应记入 HTTP RED 4xx 指标：\n{metrics_text}"
        );
    }
}
