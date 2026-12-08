//! velox-mesh 管理面鉴权与控制面出站 Token 隔离 E2E 套件（009-control-plane-auth）。
//!
//! 全部本地回环 `127.0.0.1:0` + `.no_proxy()`，覆盖 TC-2.1 与子进程黑盒验证：
//! - `tc2_1_mesh_admin_auth_rotation_redaction_and_dataplane_unaffected`：
//!   多 Token 平滑轮换、`/healthz` 豁免、401 `unauthorized` + `WWW-Authenticate: Bearer` + `traceparent`、
//!   内存日志凭据脱敏红线、以及数据面 `/proxy` 零影响；
//! - `tc2_2_mesh_subprocess_auth_fail_fast_and_outbound_token_header`：
//!   真实 `velox-mesh` binary 子进程 `enabled=true` 无 Token 启动 fail-fast、管理面鉴权、
//!   向 MockRegistry / MockConfig 出站请求附带 `Authorization: Bearer <token>`，以及 `SIGINT` 优雅退出码 0。

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use reqwest::Client;
use serde_json::Value;
use tokio::sync::watch;
use tower::ServiceExt;

use velox_common::auth::VELOX_TOKEN_HEADER;
use velox_common::test_support::mocks::{
    MockConfigServer, MockInstance, MockRegistryServer, MockUpstreamServer,
};
use velox_common::test_support::{
    capture_logs_async, init_test_tracing, pick_free_port, ChildGuard, TempDirGuard,
};
use velox_common::trace::{parse_traceparent, TRACEPARENT_HEADER};
use velox_common::{AuthConfig, AuthGuard, AuthScope};
use velox_mesh::api;
use velox_mesh::config::PluginsConfig;
use velox_mesh::discovery::Discovery;
use velox_mesh::{serve, MeshRuntime, MeshState};

struct InProcessAuthMesh {
    inbound_url: String,
    admin_url: String,
    rt: Arc<MeshRuntime>,
    shutdown_tx: watch::Sender<bool>,
}

impl Drop for InProcessAuthMesh {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

fn http_client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
        .expect("构建测试 reqwest 客户端失败")
}

async fn spawn_mesh_with_admin_auth(
    registry_endpoint: &str,
    auth_guard: AuthGuard,
) -> InProcessAuthMesh {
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
    let rt = MeshRuntime::assemble(
        state,
        &PluginsConfig::default(),
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
    .expect("MeshRuntime::assemble 失败");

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
        let admin_app = api::admin_router_with_auth(Arc::clone(&rt), auth_guard);
        let mut sd_ad = shutdown_rx;
        tokio::spawn(async move {
            let _ = axum::serve(admin_listener, admin_app)
                .with_graceful_shutdown(async move {
                    let _ = sd_ad.changed().await;
                })
                .await;
        });
    }

    InProcessAuthMesh {
        inbound_url: format!("http://{inbound_addr}"),
        admin_url: format!("http://{admin_addr}"),
        rt,
        shutdown_tx,
    }
}

async fn assert_unauthorized_response(resp: reqwest::Response, label: &str) {
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "{label} 应返回 401"
    );
    let www_auth = resp
        .headers()
        .get(header::WWW_AUTHENTICATE)
        .and_then(|v| v.to_str().ok());
    assert_eq!(
        www_auth,
        Some("Bearer"),
        "{label} 应返回 WWW-Authenticate: Bearer"
    );
    let tp = resp
        .headers()
        .get(TRACEPARENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_else(|| panic!("{label} 401 响应应携带 traceparent 头"));
    assert!(
        parse_traceparent(tp).is_some(),
        "{label} 401 响应 traceparent 格式非法：{tp}"
    );
    let body: Value = resp
        .json()
        .await
        .unwrap_or_else(|e| panic!("{label} 解析 401 JSON 失败：{e}"));
    assert_eq!(
        body["code"], "unauthorized",
        "{label} 错误码应为 unauthorized：{body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc2_1_mesh_admin_auth_rotation_redaction_and_dataplane_unaffected() {
    init_test_tracing();

    let mock_reg = MockRegistryServer::start().await;
    let upstream = MockUpstreamServer::start("auth-up").await;
    mock_reg.control().set_service_instances(
        "svc",
        vec![MockInstance::healthy(
            "svc",
            upstream.address(),
            upstream.port(),
        )],
    );

    let auth_cfg = AuthConfig {
        enabled: true,
        tokens: vec!["tok-v1".to_string(), "tok-v2".to_string()],
        protect_reads: false,
    };
    auth_cfg.validate().unwrap();
    let guard = AuthGuard::from_config(&auth_cfg, AuthScope::AllExceptHealthz);

    let mesh = spawn_mesh_with_admin_auth(mock_reg.base_url(), guard.clone()).await;
    let client = http_client();

    // 1. /healthz 豁免，无需 Token 返回 200
    let health_resp = client
        .get(format!("{}/healthz", mesh.admin_url))
        .send()
        .await
        .expect("GET /healthz 失败");
    assert_eq!(health_resp.status(), StatusCode::OK);

    // 2. 管理面所有受保护端点在无 Token 与错 Token（wrong-secret-xyz）下均返 401 + WWW-Authenticate + traceparent
    let protected_endpoints = [
        (reqwest::Method::GET, "/api/v1/mesh/status"),
        (reqwest::Method::GET, "/api/v1/mesh/protection"),
        (reqwest::Method::GET, "/metrics"),
        (reqwest::Method::POST, "/api/v1/mesh/protection/svc/reset"),
    ];

    for (method, path) in &protected_endpoints {
        let url = format!("{}{}", mesh.admin_url, path);

        let no_tok = client
            .request(method.clone(), &url)
            .send()
            .await
            .unwrap_or_else(|e| panic!("无 Token 请求 {method} {path} 失败：{e}"));
        assert_unauthorized_response(no_tok, &format!("no-token {method} {path}")).await;

        let wrong_bearer = client
            .request(method.clone(), &url)
            .header(header::AUTHORIZATION, "Bearer wrong-secret-xyz")
            .send()
            .await
            .unwrap_or_else(|e| panic!("错 Bearer 请求 {method} {path} 失败：{e}"));
        assert_unauthorized_response(wrong_bearer, &format!("wrong-bearer {method} {path}")).await;

        let wrong_custom = client
            .request(method.clone(), &url)
            .header(VELOX_TOKEN_HEADER, "wrong-secret-xyz")
            .send()
            .await
            .unwrap_or_else(|e| panic!("错 X-Velox-Token 请求 {method} {path} 失败：{e}"));
        assert_unauthorized_response(wrong_custom, &format!("wrong-custom {method} {path}")).await;
    }

    // 3. 经 capture_logs_async 断言 401 告警日志含 trace_id 且绝不泄露任何 Token 原文
    let rt_for_logs = Arc::clone(&mesh.rt);
    let guard_for_logs = guard.clone();
    let (_, log_lines) = capture_logs_async(async move {
        let cases = [
            (
                Method::GET,
                "/api/v1/mesh/status",
                Some(("authorization", "Bearer wrong-secret-xyz")),
                StatusCode::UNAUTHORIZED,
            ),
            (
                Method::POST,
                "/api/v1/mesh/protection/svc/reset",
                Some((VELOX_TOKEN_HEADER, "wrong-secret-xyz")),
                StatusCode::UNAUTHORIZED,
            ),
            (
                Method::GET,
                "/api/v1/mesh/status",
                Some(("authorization", "Bearer tok-v1")),
                StatusCode::OK,
            ),
            (
                Method::GET,
                "/metrics",
                Some(("authorization", "bearer tok-v2")),
                StatusCode::OK,
            ),
            (
                Method::POST,
                "/api/v1/mesh/protection/svc/reset",
                Some((VELOX_TOKEN_HEADER, "tok-v2")),
                StatusCode::OK,
            ),
        ];
        for (method, uri, hdr, expected_status) in cases {
            let router =
                api::admin_router_with_auth(Arc::clone(&rt_for_logs), guard_for_logs.clone());
            let mut builder = Request::builder().method(method).uri(uri);
            if let Some((k, v)) = hdr {
                builder = builder.header(k, v);
            }
            let resp = router
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), expected_status);
            assert!(
                resp.headers().contains_key(TRACEPARENT_HEADER),
                "响应应携带 traceparent：{uri}"
            );
        }
    })
    .await;

    assert!(
        log_lines
            .iter()
            .any(|l| l.contains("unauthorized") && l.contains("trace_id=")),
        "内存日志应捕获带 trace_id 的 401 告警日志，实际：{log_lines:?}"
    );
    for forbidden in ["wrong-secret-xyz", "tok-v1", "tok-v2"] {
        assert!(
            log_lines.iter().all(|l| !l.contains(forbidden)),
            "内存日志严禁泄露 Token 原文 `{forbidden}`，实际：{log_lines:?}"
        );
    }

    // 4. 多 Token 平滑轮换 + Bearer 大小写不敏感 + X-Velox-Token 全部返回 200
    let valid_headers = [
        ("authorization", "Bearer tok-v1"),
        ("authorization", "bearer tok-v2"),
        (VELOX_TOKEN_HEADER, "tok-v2"),
    ];
    for (hdr_name, hdr_val) in valid_headers {
        for (method, path) in &protected_endpoints {
            let url = format!("{}{}", mesh.admin_url, path);
            let resp = client
                .request(method.clone(), &url)
                .header(hdr_name, hdr_val)
                .send()
                .await
                .unwrap_or_else(|e| {
                    panic!("合法 Token ({hdr_name}) 请求 {method} {path} 失败：{e}")
                });
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "合法凭据 {hdr_name} 访问 {method} {path} 应返回 200"
            );
        }
    }

    // 5. 数据面 /proxy/svc/ping 无需 Token 正常转发返回 200
    let proxy_resp = client
        .get(format!("{}/proxy/svc/ping", mesh.inbound_url))
        .send()
        .await
        .expect("数据面代理请求失败");
    assert_eq!(
        proxy_resp.status(),
        StatusCode::OK,
        "数据面不挂管理面鉴权，无需 Token 应正常返回 200"
    );
    let proxy_body: Value = proxy_resp.json().await.expect("解析数据面响应 JSON 失败");
    assert_eq!(proxy_body["tag"], "auth-up");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tc2_2_mesh_subprocess_auth_fail_fast_and_outbound_token_header() {
    init_test_tracing();

    let bin = env!("CARGO_BIN_EXE_velox-mesh");

    // 1. VELOX_MESH__AUTH__ENABLED=true 且无 tokens → 启动 fail-fast 非零退出
    let fail_out = Command::new(bin)
        .env("VELOX_MESH__AUTH__ENABLED", "true")
        .env_remove("VELOX_MESH__AUTH__TOKENS")
        .env_remove("VELOX_MESH__LOG__LEVEL")
        .env_remove("RUST_LOG")
        .output()
        .expect("执行 velox-mesh fail-fast 检查失败");
    assert!(
        !fail_out.status.success(),
        "VELOX_MESH__AUTH__ENABLED=true 但无 Token 时必须非零退出"
    );
    let stderr = String::from_utf8_lossy(&fail_out.stderr);
    assert!(
        stderr.contains("auth") || stderr.contains("Token"),
        "fail-fast stderr 应给出鉴权配置错误原因：{stderr}"
    );

    // 2. 启动真实 binary：开启管理面多 Token 鉴权 + 出站 Registry/Config Bearer Token
    let mock_reg = MockRegistryServer::start().await;
    let mock_cfg = MockConfigServer::start().await;
    let upstream = MockUpstreamServer::start("subproc-auth-up").await;
    mock_reg.control().set_service_instances(
        "svc",
        vec![MockInstance::healthy(
            "svc",
            upstream.address(),
            upstream.port(),
        )],
    );

    let dir = TempDirGuard::new("velox-mesh-auth-e2e").unwrap();
    let log_dir = dir.path().join("logs");
    let inbound_port = pick_free_port();
    let admin_port = pick_free_port();

    let mut child = ChildGuard::new(
        Command::new(bin)
            .env(
                "VELOX_MESH__SERVER__INBOUND_ADDR",
                format!("127.0.0.1:{inbound_port}"),
            )
            .env(
                "VELOX_MESH__SERVER__ADMIN_ADDR",
                format!("127.0.0.1:{admin_port}"),
            )
            .env("VELOX_MESH__REGISTRY__ENDPOINT", mock_reg.base_url())
            .env("VELOX_MESH__REGISTRY__AUTH_TOKEN", "reg-tok-9")
            .env("VELOX_MESH__CONFIG_CENTER__ENABLED", "true")
            .env("VELOX_MESH__CONFIG_CENTER__ENDPOINT", mock_cfg.base_url())
            .env("VELOX_MESH__CONFIG_CENTER__AUTH_TOKEN", "cfg-tok-9")
            .env("VELOX_MESH__AUTH__ENABLED", "true")
            .env("VELOX_MESH__AUTH__TOKENS", "adm-1,adm-2")
            .env("VELOX_MESH__LOG__DIR", &log_dir)
            .env("VELOX_MESH__LOG__LEVEL", "warn")
            .env_remove("RUST_LOG")
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("all_proxy")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("启动 velox-mesh 子进程失败"),
    );

    let client = http_client();
    let admin_base = format!("http://127.0.0.1:{admin_port}");

    // 等待管理面 /healthz 就绪（免鉴权）
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < ready_deadline {
        if let Ok(Some(st)) = child.try_wait() {
            panic!("velox-mesh 子进程提前退出：{st}");
        }
        if let Ok(resp) = client.get(format!("{admin_base}/healthz")).send().await {
            if resp.status() == StatusCode::OK {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "velox-mesh 子进程应在超时前使 /healthz 就绪");

    // 管理面无 Token 返回 401，带合法 Token 返回 200
    let unauth = client
        .get(format!("{admin_base}/api/v1/mesh/status"))
        .send()
        .await
        .expect("无 Token 请求子进程 /status 失败");
    assert_unauthorized_response(unauth, "subprocess no-token /status").await;

    let auth_bearer = client
        .get(format!("{admin_base}/api/v1/mesh/status"))
        .header(header::AUTHORIZATION, "Bearer adm-1")
        .send()
        .await
        .expect("Bearer adm-1 请求子进程 /status 失败");
    assert_eq!(auth_bearer.status(), StatusCode::OK);

    let auth_custom = client
        .get(format!("{admin_base}/api/v1/mesh/status"))
        .header(VELOX_TOKEN_HEADER, "adm-2")
        .send()
        .await
        .expect("X-Velox-Token adm-2 请求子进程 /status 失败");
    assert_eq!(auth_custom.status(), StatusCode::OK);

    // 断言 MockRegistryServer 与 MockConfigServer 均收到带对应 Bearer Token 的出站请求
    let outbound_deadline = Instant::now() + Duration::from_secs(5);
    let mut reg_seen = false;
    let mut cfg_seen = false;
    while Instant::now() < outbound_deadline {
        let reg_reqs = mock_reg.control().recorded_requests();
        reg_seen = !reg_reqs.is_empty()
            && reg_reqs.iter().any(|r| {
                r.headers.get("authorization").map(String::as_str) == Some("Bearer reg-tok-9")
            });
        let cfg_reqs = mock_cfg.control().recorded_requests();
        cfg_seen = !cfg_reqs.is_empty()
            && cfg_reqs.iter().any(|r| {
                r.headers.get("authorization").map(String::as_str) == Some("Bearer cfg-tok-9")
            });
        if reg_seen && cfg_seen {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        reg_seen,
        "MockRegistryServer 应收到携带 authorization: Bearer reg-tok-9 的请求，实际：{:?}",
        mock_reg.control().recorded_requests()
    );
    assert!(
        cfg_seen,
        "MockConfigServer 应收到携带 authorization: Bearer cfg-tok-9 的请求，实际：{:?}",
        mock_cfg.control().recorded_requests()
    );

    // 释放空闲连接池后发送 SIGINT，验证优雅退出码 0
    drop(client);
    let exited = child
        .sigint_and_wait(Duration::from_secs(5))
        .await
        .expect("velox-mesh 子进程收到 SIGINT 后未在 5s 内优雅退出");
    assert!(
        exited.success(),
        "velox-mesh 子进程收到 SIGINT 应以 0 码优雅退出：{exited:?}"
    );
}
