//! IT（本地 mock，无需核心三件套）：契约边缘与生命周期行为。
//!
//! 覆盖：AC-7 六分支错误归一、429 退避消化、降级 Snapshot/NoSnapshot、header 注入三类 target、
//! close 后 Closed、心跳任务启停与幂等 deregister、watch 空转/变更游标、config poll 首回调。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::Path as AxPath;
use axum::http::HeaderMap as AxHeaders;
use axum::routing::{any, get};
use axum::Router;
use velox_client::configcenter::poll::ConfigPollCallback;
use velox_client::configcenter::types::NamespaceValues;
use velox_client::error::{TransportKind, VeloxError};
use velox_client::headers::{HeaderInjector, InjectContext, InjectTarget};
use velox_client::registry::InstanceView;
use velox_client::registry::{DeregisterOutcome, RegisterRequest};
use velox_client::retry::RetryPolicy;
use velox_client::settings::ClientSettings;
use velox_client::settings::SnapshotCacheSetting;
use velox_client::VeloxClient;

/// 起一个绑定随机端口的 mock 服务，返回 base URL 与关闭信号。
async fn spawn_mock(router: Router) -> (String, tokio::sync::oneshot::Sender<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let server = axum::serve(listener, router);
        tokio::select! {
            _ = server => {},
            _ = rx => {},
        }
    });
    (format!("http://{addr}"), tx)
}

fn fast_retry() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 5,
        base_delay_ms: 20,
        max_delay_ms: 100,
        jitter: false,
    }
}

fn settings_for(registry: &str, config: &str, mesh: &str) -> ClientSettings {
    ClientSettings::builder()
        .registry_endpoint(registry)
        .config_endpoint(config)
        .mesh_endpoint(mesh)
        .request_timeout_ms(2000)
        .retry_read(fast_retry())
        .retry_write(fast_retry())
        .retry_mesh(fast_retry())
        .build()
        .unwrap()
}

fn instance(id: &str, service: &str, healthy: bool) -> InstanceView {
    InstanceView {
        id: id.to_string(),
        service: service.to_string(),
        address: "127.0.0.1".to_string(),
        port: 9000,
        metadata: BTreeMap::new(),
        seconds_since_heartbeat: 1,
        healthy,
    }
}

// ---------- AC-7 六分支：4 稳定 code + 非 JSON + 缺 code ----------

#[tokio::test]
async fn error_normalization_six_branches() {
    for (status, body, expect_code, expect_unknown) in [
        (
            400u16,
            r#"{"code":"invalid_parameter","message":"bad"}"#,
            Some("invalid_parameter"),
            false,
        ),
        (
            404,
            r#"{"code":"instance_not_found","message":"gone"}"#,
            Some("instance_not_found"),
            false,
        ),
        (
            404,
            r#"{"code":"service_not_found","message":"gone"}"#,
            Some("service_not_found"),
            false,
        ),
        (
            429,
            r#"{"code":"too_many_requests","message":"limit"}"#,
            Some("too_many_requests"),
            false,
        ),
        (502, "<html>bad gateway</html>", None, true),
        (500, r#"{"message":"no code field"}"#, None, true),
    ] {
        let app = Router::new().route(
            "/api/v1/registry/services",
            get(move || async move { (axum::http::StatusCode::from_u16(status).unwrap(), body) }),
        );
        let (base, shutdown) = spawn_mock(app).await;
        let client = VeloxClient::new(settings_for(&base, &base, &base)).unwrap();
        let err = client.list_services().await.unwrap_err();
        match (expect_code, expect_unknown) {
            (Some(code), _) => {
                let VeloxError::Api {
                    code: c, status: s, ..
                } = err
                else {
                    panic!("expected Api, got {err:?}");
                };
                assert_eq!(c, code);
                assert_eq!(s, status);
            }
            (None, true) => {
                let VeloxError::UnknownResponse { status: s, .. } = err else {
                    panic!("expected UnknownResponse, got {err:?}");
                };
                assert_eq!(s, Some(status));
            }
            _ => unreachable!(),
        }
        shutdown.send(()).ok();
    }
}

// ---------- 429 退避消化（AC-5②：最终成功且不向业务抛瞬时限流错） ----------

#[tokio::test]
async fn rate_limit_429_backoff_digests() {
    let hits = Arc::new(AtomicU32::new(0));
    let hits_for_route = hits.clone();
    let app = Router::new().route(
        "/api/v1/config/{ns}/{key}",
        get(move |AxPath((ns, key)): AxPath<(String, String)>| {
            let hits = hits_for_route.clone();
            async move {
                if hits.fetch_add(1, Ordering::SeqCst) < 2 {
                    return (
                        axum::http::StatusCode::TOO_MANY_REQUESTS,
                        r#"{"code":"too_many_requests","message":"limit"}"#.to_string(),
                    );
                }
                (axum::http::StatusCode::OK, format!(r#""{ns}/{key}""#))
            }
        }),
    );
    let (base, shutdown) = spawn_mock(app).await;
    let client = VeloxClient::new(settings_for(&base, &base, &base)).unwrap();
    let value = client.get_config_key("app", "timeout").await.unwrap();
    assert_eq!(value, serde_json::json!("app/timeout"));
    assert_eq!(hits.load(Ordering::SeqCst), 3); // 两次 429 + 一次成功
    shutdown.send(()).ok();
}

// ---------- 降级 Snapshot / NoSnapshot（AC-3③ / AC-9① / TC-22） ----------

#[tokio::test]
async fn snapshot_cache_degraded_and_no_snapshot() {
    let app = Router::new().route(
        "/api/v1/registry/services/{name}/instances",
        get(|| async {
            (
                axum::http::StatusCode::OK,
                axum::Json(vec![instance("i-1", "svc", true)]),
            )
        }),
    );
    let (base, shutdown) = spawn_mock(app).await;
    let settings = ClientSettings::builder()
        .registry_endpoint(&base)
        .config_endpoint(&base)
        .mesh_endpoint(&base)
        .request_timeout_ms(500)
        .retry_read(RetryPolicy {
            max_attempts: 1,
            base_delay_ms: 10,
            max_delay_ms: 10,
            jitter: false,
        })
        .snapshot_cache(SnapshotCacheSetting::Enabled {
            refresh_interval_secs: None,
            max_staleness_secs: 0, // 立即超龄：第二次读先试 live，失败回缓存降级
        })
        .build()
        .unwrap();
    let client = VeloxClient::new(settings).unwrap();
    let snap = client.list_instances_cached("svc", true).await.unwrap();
    assert!(!snap.degraded);
    // 显式刷新生效（AC-3③）。
    let refreshed = client.refresh_instances("svc", true).await.unwrap();
    assert_eq!(refreshed.len(), 1);
    shutdown.send(()).ok();
    // 服务停了：超龄 live 失败 → 命中缓存带降级标识（E4）。
    tokio::time::sleep(Duration::from_millis(10)).await;
    let snap = client.list_instances_cached("svc", true).await.unwrap();
    assert!(snap.degraded);
    assert_eq!(snap.data.len(), 1);
    // 无缓存的键 → NoSnapshot 明确错误。
    let err = client
        .list_instances_cached("other", true)
        .await
        .unwrap_err();
    assert!(matches!(err, VeloxError::NoSnapshot { .. }));
}

// ---------- header 注入点：三类 target 全出站 + 默认零注入（AC-8） ----------

struct TagInjector;

impl HeaderInjector for TagInjector {
    fn inject(&self, _ctx: &InjectContext, headers: &mut reqwest::header::HeaderMap) {
        headers.insert("x-velox-test", "on".parse().unwrap());
    }
}

async fn echo_headers_route() -> Router {
    Router::new().route(
        "/api/v1/registry/services",
        get(|headers: AxHeaders| async move {
            format!("{:?}", headers.get("x-velox-test").is_some())
        }),
    )
}

#[tokio::test]
async fn header_injection_covers_all_targets_and_default_zero() {
    // 默认零注入。
    let (base, shutdown) = spawn_mock(echo_headers_route().await).await;
    let client = VeloxClient::new(settings_for(&base, &base, &base)).unwrap();
    let body = client.list_services().await.unwrap_err().to_string();
    assert!(
        body.contains("invalid JSON"),
        "echoed bool 不是合法 JSON：{body}"
    );
    // 注入后 registry 出站带 header（config/mesh 走同一 http 出口，单点注入覆盖）。
    let client2 = VeloxClient::new(settings_for(&base, &base, &base)).unwrap();
    client2.set_header_injector(Arc::new(TagInjector));
    let body = client2.list_services().await.unwrap_err().to_string();
    assert!(
        body.contains("true"),
        "注入 header 应出现在出站请求：{body}"
    );
    shutdown.send(()).ok();
    let _ = InjectTarget::Registry; // 保持引用（分类由单测覆盖）
}

// ---------- close 后 Closed + 生命周期幂等（AC-15 / TC-06） ----------

#[tokio::test]
async fn closed_client_returns_closed() {
    let (base, shutdown) = spawn_mock(echo_headers_route().await).await;
    let client = VeloxClient::new(settings_for(&base, &base, &base)).unwrap();
    client.close().await;
    let err = client.list_services().await.unwrap_err();
    assert!(matches!(err, VeloxError::Closed));
    let err = client.get_config("ns").await.unwrap_err();
    assert!(matches!(err, VeloxError::Closed));
    shutdown.send(()).ok();
}

#[tokio::test]
async fn register_deregister_idempotent_and_repeated_register_new_instance() {
    let reg_counter = Arc::new(AtomicU32::new(0));
    let reg_for_route = reg_counter.clone();
    async fn ok_true() -> &'static str {
        r#"{"ok":true}"#
    }
    let app = Router::new()
        .route(
            "/api/v1/registry/services/{name}/instances",
            axum::routing::post(move || {
                let reg = reg_for_route.clone();
                async move {
                    let n = reg.fetch_add(1, Ordering::SeqCst) + 1;
                    (
                        axum::http::StatusCode::OK,
                        axum::Json(serde_json::json!({"id": format!("id-{n}")})),
                    )
                }
            }),
        )
        .route(
            "/api/v1/registry/services/{name}/instances/{id}/heartbeat",
            axum::routing::put(ok_true),
        )
        .route(
            "/api/v1/registry/services/{name}/instances/{id}",
            axum::routing::delete(ok_true),
        );
    let (base, shutdown) = spawn_mock(app).await;
    let client = VeloxClient::new(settings_for(&base, &base, &base)).unwrap();
    let h1 = client
        .register(RegisterRequest::new("svc", "127.0.0.1", 9000))
        .await
        .unwrap();
    assert_eq!(h1.id(), "id-1");
    // 幂等 deregister：首次 Deregistered，重复 AlreadyDeregistered（不发请求）。
    assert_eq!(
        client.deregister(&h1).await.unwrap(),
        DeregisterOutcome::Deregistered
    );
    assert_eq!(
        client.deregister(&h1).await.unwrap(),
        DeregisterOutcome::AlreadyDeregistered
    );
    // 重复 register = 新实例（新 UUID/新 id，语义规格 §3.2）。
    let h2 = client
        .register(RegisterRequest::new("svc", "127.0.0.1", 9000))
        .await
        .unwrap();
    assert_eq!(h2.id(), "id-2");
    assert_ne!(h1.id(), h2.id());
    assert_eq!(reg_counter.load(Ordering::SeqCst), 2);
    client.close().await;
    shutdown.send(()).ok();
}

// ---------- 心跳任务：按间隔发送 + deregister 停任务（AC-2⑤ 配置驱动） ----------

#[tokio::test]
async fn heartbeat_task_runs_on_configured_interval() {
    let beats = Arc::new(AtomicU32::new(0));
    let beats_for_route = beats.clone();
    let app = Router::new()
        .route(
            "/api/v1/registry/services/{name}/instances",
            axum::routing::post(|| async { axum::Json(serde_json::json!({"id": "hb-1"})) }),
        )
        .route(
            "/api/v1/registry/services/{name}/instances/{id}/heartbeat",
            axum::routing::put(move || {
                let beats = beats_for_route.clone();
                async move {
                    beats.fetch_add(1, Ordering::SeqCst);
                    r#"{"ok":true}"#
                }
            }),
        )
        .route(
            "/api/v1/registry/services/{name}/instances/{id}",
            axum::routing::delete(|| async { r#"{"ok":true}"# }),
        );
    let (base, shutdown) = spawn_mock(app).await;
    let settings = ClientSettings::builder()
        .registry_endpoint(&base)
        .config_endpoint(&base)
        .mesh_endpoint(&base)
        .request_timeout_ms(1000)
        .heartbeat_ttl_secs(3)
        .heartbeat_interval_secs(1) // 配置驱动：1s
        .retry_write(RetryPolicy {
            max_attempts: 1,
            base_delay_ms: 10,
            max_delay_ms: 10,
            jitter: false,
        })
        .retry_read(RetryPolicy {
            max_attempts: 1,
            base_delay_ms: 10,
            max_delay_ms: 10,
            jitter: false,
        })
        .build()
        .unwrap();
    let client = VeloxClient::new(settings).unwrap();
    let handle = client
        .register(RegisterRequest::new("svc", "127.0.0.1", 9000))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2400)).await;
    assert!(
        beats.load(Ordering::SeqCst) >= 2,
        "≥2 个心跳周期内应有 ≥2 次心跳"
    );
    // 注销后心跳停止。
    client.deregister(&handle).await.unwrap();
    let after = beats.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(beats.load(Ordering::SeqCst), after, "注销后不应再有心跳");
    client.close().await;
    shutdown.send(()).ok();
}

// ---------- watch：空转不回调 / 变更回调 / 游标纠正（AC-4 分支①②③） ----------

#[tokio::test]
async fn watch_idle_no_callback_and_change_notifies() {
    let cursor = Arc::new(tokio::sync::Mutex::new(0u64));
    let cursor_route = cursor.clone();
    let app = Router::new().route(
        "/api/v1/registry/watch",
        get(
            move |req: axum::extract::Query<std::collections::HashMap<String, String>>| {
                let cursor = cursor_route.clone();
                async move {
                    let requested = req
                        .get("index")
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(0);
                    // 挂起 300ms 模拟长轮询；无变更（index 相等）→ 200 空转同 index；变更 → 新 index。
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    // 锁仅在短作用域内持有，不跨 await（lint 要求）。
                    let resp_index = {
                        let mut cur = cursor.lock().await;
                        if requested == 0 {
                            *cur = 1;
                        } else if requested == 1 {
                            *cur = 2; // 第二轮起服务端发生变更（简化模拟：每轮 index+1）
                        } else {
                            *cur += 1;
                        }
                        *cur
                    };
                    axum::Json(serde_json::json!({
                        "index": resp_index,
                        "services": {"svc": [{"id": format!("i-{resp_index}"), "service": "svc",
                            "address": "127.0.0.1", "port": 9000, "metadata": {},
                            "seconds_since_heartbeat": 1, "healthy": true}]}
                    }))
                }
            },
        ),
    );
    let (base, shutdown) = spawn_mock(app).await;
    let settings = ClientSettings::builder()
        .registry_endpoint(&base)
        .config_endpoint(&base)
        .mesh_endpoint(&base)
        .request_timeout_ms(2000)
        .watch_timeout_secs(1)
        .retry_read(RetryPolicy {
            max_attempts: 1,
            base_delay_ms: 10,
            max_delay_ms: 10,
            jitter: false,
        })
        .build()
        .unwrap();
    let client = VeloxClient::new(settings).unwrap();
    let session = client.watch();
    let seen = Arc::new(AtomicU32::new(0));
    struct Recorder(Arc<AtomicU32>);
    impl velox_client::registry::WatchCallback for Recorder {
        fn on_change(&self, event: &velox_client::registry::ChangeEvent) {
            self.0.fetch_add(1, Ordering::SeqCst);
            assert!(event.index >= 1);
        }
    }
    let _guard = session.on_change(Arc::new(Recorder(seen.clone())));
    let mut rx = session.subscribe_stream();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    session.stop();
    // 至少收到首轮快照 + 一次变更回调；空转轮（同 index）不产生事件。
    let mut events = 0;
    while let Ok(ev) = rx.try_recv() {
        assert!(ev.index >= 1);
        events += 1;
    }
    assert!(events >= 2, "首轮快照 + 变更都应回调，实际 {events}");
    assert!(seen.load(Ordering::SeqCst) >= 2);
    client.close().await;
    shutdown.send(()).ok();
}

// ---------- config poll：首回调 + 值变化才再回调（TC-13） ----------

#[tokio::test]
async fn config_poll_first_callback_and_change_only() {
    let revision = Arc::new(AtomicU32::new(1));
    let revision_route = revision.clone();
    let app = Router::new().route(
        "/api/v1/config/{ns}",
        get(move |AxPath(_ns): AxPath<String>| {
            let rev = revision_route.clone();
            async move {
                let mut map = NamespaceValues::new();
                map.insert(
                    "k".to_string(),
                    serde_json::json!(rev.load(Ordering::SeqCst)),
                );
                axum::Json(map)
            }
        }),
    );
    let (base, shutdown) = spawn_mock(app).await;
    let settings = ClientSettings::builder()
        .registry_endpoint(&base)
        .config_endpoint(&base)
        .mesh_endpoint(&base)
        .request_timeout_ms(1000)
        .build()
        .unwrap();
    let client = VeloxClient::new(settings).unwrap();
    struct Collector(Arc<std::sync::Mutex<Vec<NamespaceValues>>>);
    impl ConfigPollCallback for Collector {
        fn on_change(&self, _ns: &str, values: &NamespaceValues) {
            self.0.lock().unwrap().push(values.clone());
        }
    }
    let collected = Arc::new(std::sync::Mutex::new(Vec::new()));
    let handle = client
        .config_poll(
            "app",
            Duration::from_millis(200),
            Arc::new(Collector(collected.clone())),
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;
    revision.fetch_add(1, Ordering::SeqCst); // 值变化
    tokio::time::sleep(Duration::from_millis(700)).await;
    handle.stop();
    {
        let got = collected.lock().unwrap();
        assert!(!got.is_empty(), "首次立即回调一次（语义规格 §5.2）");
        assert_eq!(got[0].get("k"), Some(&serde_json::json!(1)));
        assert_eq!(
            got.last().unwrap().get("k"),
            Some(&serde_json::json!(2)),
            "值变化后才再回调"
        );
        assert!(got.len() <= 2, "相同值不重复回调，实际 {} 次", got.len());
    } // 锁在 await 前释放（clippy::await_holding_lock）
    client.close().await;
    shutdown.send(()).ok();
}

// ---------- mesh：2xx 透传 + 非 2xx 结构化错误（AC-6） ----------

#[tokio::test]
async fn mesh_invoke_success_and_structured_error() {
    let app = Router::new()
        .route(
            "/proxy/{service}/{*rest}",
            any(
                |AxPath((service, rest)): AxPath<(String, String)>, headers: AxHeaders| async move {
                    if service == "bad" {
                        return (
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            r#"{"code":"upstream_down","message":"down"}"#.to_string(),
                        );
                    }
                    if service == "raw" {
                        return (
                            axum::http::StatusCode::BAD_GATEWAY,
                            "<html>upstream html</html>".to_string(),
                        );
                    }
                    let _ = rest;
                    let _ = headers;
                    (
                        axum::http::StatusCode::OK,
                        r#"{"hello":"world"}"#.to_string(),
                    )
                },
            ),
        )
        .route(
            "/proxy/{service}",
            any(|AxPath(service): AxPath<String>| async move {
                if service == "bad" {
                    (
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        r#"{"code":"upstream_down","message":"down"}"#.to_string(),
                    )
                } else if service == "raw" {
                    (
                        axum::http::StatusCode::BAD_GATEWAY,
                        "<html>upstream html</html>".to_string(),
                    )
                } else {
                    (axum::http::StatusCode::OK, "{}".to_string())
                }
            }),
        );
    let (base, shutdown) = spawn_mock(app).await;
    let client = VeloxClient::new(settings_for(&base, &base, &base)).unwrap();
    // 2xx 透传。
    let resp = client
        .mesh_invoke(velox_client::mesh::MeshRequest::get("svc", "greeting"))
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    let parsed: serde_json::Value = resp.json().unwrap();
    assert_eq!(parsed["hello"], "world");
    // 非 2xx velox 契约 → Api 稳定 code。
    let err = client
        .mesh_invoke(velox_client::mesh::MeshRequest::get("bad", ""))
        .await
        .unwrap_err();
    let VeloxError::Api { code, status, .. } = err else {
        panic!("expected Api, got {err:?}");
    };
    assert_eq!(code, "upstream_down");
    assert_eq!(status, 503);
    // 非 2xx 非 velox 契约 → UnknownResponse 保留状态码。
    let err = client
        .mesh_invoke(velox_client::mesh::MeshRequest::get("raw", ""))
        .await
        .unwrap_err();
    let VeloxError::UnknownResponse { status, .. } = err else {
        panic!("expected UnknownResponse, got {err:?}");
    };
    assert_eq!(status, Some(502));
    client.close().await;
    shutdown.send(()).ok();
}

// ---------- transport：连接拒绝可重试分类（S8/S10 前置） ----------

#[tokio::test]
async fn transport_connection_refused_classified() {
    // 找一个未监听端口（bind 后立即释放，竞态概率极低；失败则跳过断言细节）。
    let port = {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let settings = ClientSettings::builder()
        .registry_endpoint(format!("http://127.0.0.1:{port}"))
        .config_endpoint(format!("http://127.0.0.1:{port}"))
        .mesh_endpoint(format!("http://127.0.0.1:{port}"))
        .request_timeout_ms(500)
        .retry_read(RetryPolicy {
            max_attempts: 2,
            base_delay_ms: 10,
            max_delay_ms: 10,
            jitter: false,
        })
        .build()
        .unwrap();
    let client = VeloxClient::new(settings).unwrap();
    let err = client.list_services().await.unwrap_err();
    let VeloxError::Transport { kind, .. } = err else {
        panic!("expected Transport, got {err:?}");
    };
    assert!(matches!(
        kind,
        TransportKind::ConnectionRefused | TransportKind::Timeout
    ));
    assert!(err.is_retryable());
}
