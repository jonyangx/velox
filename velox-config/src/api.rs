//! HTTP 层：协议转换，不含业务逻辑（见开发规范第 2 节）。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Path, Request, State};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use velox_common::metrics::{status_class, MetricsRegistry};

use crate::error::AppError;
use crate::limit::{self, ConcurrencyLimit};
use crate::store::Store;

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
/// 并挂载 HTTP RED 指标中间件与 W3C `traceparent` / `x-request-id` 中间件。
pub fn with_observability<S>(
    routes: Router<S>,
    store: &Arc<Store>,
    limit: ConcurrencyLimit,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let metrics = MetricsRegistry::new();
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
        .layer(middleware::from_fn_with_state(
            metrics,
            http_metrics_middleware,
        ))
        .layer(middleware::from_fn(|req, next| {
            velox_common::trace::trace_middleware("velox-config", req, next)
        }))
}

/// 签名变更：新增上限参数。仅 main.rs 调用，无外部消费者，非破坏性。
pub fn router(store: Arc<Store>, max_concurrent_requests: usize) -> Router {
    let limit = ConcurrencyLimit::new(max_concurrent_requests);
    let routes = limit_routes(
        limit.clone(),
        Router::new()
            .route(
                "/api/v1/config/{namespace}/{key}",
                get(get_item).put(put_item).delete(delete_item),
            )
            .route("/api/v1/config/{namespace}", get(list_namespace))
            .route("/api/v1/config", get(list_namespaces)),
    )
    .route("/healthz", get(healthz)); // 豁免限流（Q1 默认方案）

    with_observability(routes, &store, limit).with_state(store)
}

/// 低基数端点归类（严禁将 namespace / key 原始路径写入 Prometheus 标签）。
fn classify_endpoint(path: &str) -> &'static str {
    match path {
        "/healthz" => "healthz",
        "/metrics" => "metrics",
        "/api/v1/config" => "namespaces",
        _ => {
            if let Some(rest) = path.strip_prefix("/api/v1/config/") {
                let mut segs = rest.split('/');
                match (segs.next(), segs.next(), segs.next()) {
                    (Some(ns), None, None) if !ns.is_empty() => "namespace",
                    (Some(ns), Some(key), None) if !ns.is_empty() && !key.is_empty() => "item",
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
        Err(AppError(crate::store::StoreError::NotFound {
            namespace,
            key,
        }))
    }
}

async fn list_namespace(
    State(store): State<Arc<Store>>,
    Path(namespace): Path<String>,
) -> Result<Json<BTreeMap<String, Value>>, AppError> {
    let items = store.list(&namespace).await?.ok_or_else(|| {
        AppError(crate::store::StoreError::NotFound {
            namespace: namespace.clone(),
            key: "*".to_string(),
        })
    })?;
    Ok(Json(items))
}

async fn list_namespaces(State(store): State<Arc<Store>>) -> Result<Json<Vec<String>>, AppError> {
    Ok(Json(store.list_namespaces().await?))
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
        assert_eq!(classify_endpoint("/api/v1/config/svc-a"), "namespace");
        assert_eq!(classify_endpoint("/api/v1/config/svc-a/key1"), "item");
        assert_eq!(classify_endpoint("/api/v1/config/"), "other");
        assert_eq!(classify_endpoint("/api/v1/config/svc-a/"), "other");
        assert_eq!(classify_endpoint("/api/v1/config/a/b/c"), "other");
        assert_eq!(classify_endpoint("/nope"), "other");
    }
}
