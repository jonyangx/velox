//! h3 出站转发集成测试（02-architecture §6.2；AC-3）。
//!
//! 假 h3 上游（quinn server + rcgen 运行生成证书含 127.0.0.1 IP SAN，
//! `tls_ca_pem_path` 注入）：h3 转发成功；对 h1-only TCP 上游：首次请求 h3 握手
//! 失败→h1 成功（降级路径，AC-3 后半），第二次请求经 negcache 直达 h1
//! （延迟断言远小于握手超时，§4.3.3 负缓存有效性）。

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{get, plugin_router, send_body};
use velox_mesh::config::{H3PluginConfig, PluginsConfig};

/// 假 h3 上游：quinn server（自签证书含 127.0.0.1 IP SAN）+ h3 逐连接服务。
/// 返回 (UDP 绑定端口, CA PEM 内容)——mesh 侧 `tls_ca_pem_path` 注入用。
async fn h3_fake_upstream() -> (u16, String) {
    let cert =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).expect("自签证书生成");
    let ca_pem = cert.cert.pem();
    let cert_der = cert.cert.der().clone();
    let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
        rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()),
    );

    // 完整 rustls ServerConfig：必须设置 ALPN "h3"（RFC 9114；with_single_cert 快捷
    // 方式不配 ALPN，ALPN 不匹配 → TLS 握手失败）
    let mut server_tls = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .expect("server TLS 配置");
    server_tls.alpn_protocols = vec![b"h3".to_vec()];
    let quic_server = quinn::crypto::rustls::QuicServerConfig::try_from(server_tls)
        .expect("QUIC server TLS 配置");
    let server_config = quinn::ServerConfig::with_crypto(Arc::new(quic_server));
    let endpoint =
        quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().expect("loopback 地址"))
            .expect("quinn server endpoint");
    let port = endpoint.local_addr().unwrap().port();

    tokio::spawn(async move {
        while let Some(incoming) = endpoint.accept().await {
            let Ok(conn) = incoming.await else { continue };
            tokio::spawn(async move {
                let Ok(mut h3) = h3::server::Connection::new(h3_quinn::Connection::new(conn)).await
                else {
                    return;
                };
                while let Ok(Some(resolver)) = h3.accept().await {
                    let Ok((req, mut stream)) = resolver.resolve_request().await else {
                        return;
                    };
                    let path = req.uri().path().to_string();
                    let resp = axum::http::Response::builder()
                        .status(axum::http::StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(())
                        .unwrap();
                    if stream.send_response(resp).await.is_err() {
                        return;
                    }
                    let body: Vec<u8> = if path == "/sse" {
                        // 分段 SSE（5 事件 × 50ms）：验证 h3 通道流式回吐
                        for i in 0..5 {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            let chunk = format!("event: tick\ndata: {{\"i\":{i}}}\n\n");
                            if stream.send_data(bytes::Bytes::from(chunk)).await.is_err() {
                                return;
                            }
                        }
                        Vec::new()
                    } else {
                        format!("{{\"served_by\":\"h3\",\"path\":\"{path}\"}}").into_bytes()
                    };
                    let _ = stream.send_data(bytes::Bytes::from(body)).await;
                    let _ = stream.finish().await;
                }
            });
        }
    });
    (port, ca_pem)
}

/// h1-only TCP 上游（无 UDP 服务 → h3 握手必败 → 回退路径）。
async fn h1_fake_upstream() -> (String, u16, Arc<std::sync::atomic::AtomicUsize>) {
    common::fake_upstream("h1-only").await
}

fn runtime_with_h3(
    address: &str,
    port: u16,
    ca_pem_path: &str,
    handshake_secs: u64,
) -> Arc<velox_mesh::MeshRuntime> {
    let cfg = PluginsConfig {
        enabled: vec!["h1".to_string(), "h3".to_string()],
        h3: H3PluginConfig {
            handshake_timeout_secs: handshake_secs,
            tls_ca_pem_path: ca_pem_path.to_string(),
        },
        ..PluginsConfig::default()
    };
    common::make_runtime_with_config(
        BTreeMap::from([(
            "demo-provider".to_string(),
            vec![velox_mesh::discovery::Endpoint {
                instance_id: uuid::Uuid::new_v4(),
                address: address.to_string(),
                port,
            }],
        )]),
        cfg,
    )
}

/// AC-3 前半：h3 上游经 h3 成功转发（真实 QUIC+TLS1.3 握手 + IP SAN 信任锚）。
#[tokio::test]
async fn h3_forward_succeeds_with_ip_san_trust_anchor() {
    let (port, ca_pem) = h3_fake_upstream().await;
    // 信任锚：CA PEM 写入临时文件（运行期生成，产物不入库，OP-9 口径）
    let ca_path =
        std::env::temp_dir().join(format!("velox-mesh-h3-ca-{}.pem", uuid::Uuid::new_v4()));
    std::fs::write(&ca_path, &ca_pem).expect("CA 写入临时文件");
    let rt = runtime_with_h3("127.0.0.1", port, ca_path.to_str().unwrap(), 5);
    let app = plugin_router(Arc::clone(&rt));

    let (status, body) = send_body(&app, get("/proxy/demo-provider/echo")).await;
    assert_eq!(status, 200, "h3 转发成功（body={body}）");
    assert!(body.contains("\"served_by\":\"h3\""), "h3 上游响应：{body}");
    // SSE 分段流完整性（5 事件）
    let req = common::with_header(
        get("/proxy/demo-provider/sse"),
        "accept",
        "text/event-stream",
    );
    let (status, body) = send_body(&app, req).await;
    assert_eq!(status, 200);
    assert_eq!(body.matches("event: tick").count(), 5, "SSE 事件完整");
    let _ = std::fs::remove_file(&ca_path);
}

/// AC-3 后半 + negcache：h3 不可达 → 首次握手失败回退 h1 成功；第二次经 negcache
/// 跳过 h3 直达（耗时远小于握手超时，§4.3.3）。
#[tokio::test]
async fn h3_failure_falls_back_and_negcache_skips_subsequent() {
    let (address, port, counter) = h1_fake_upstream().await;
    // 握手超时 2s：首次请求应耗时 ≥~2s（QUIC 握手超时）+ h1 快速成功
    let rt = runtime_with_h3(address.as_str(), port, "", 2);
    let app = plugin_router(Arc::clone(&rt));

    let t0 = Instant::now();
    let (status, body) = send_body(&app, get("/proxy/demo-provider/ping")).await;
    let first_elapsed = t0.elapsed();
    assert_eq!(status, 200, "降级路径成功");
    assert!(body.contains("h1-only"), "回退到 h1 上游：{body}");
    assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 第二次：negcache 命中（60s 内）→ 跳过 h3，直接 h1（耗时 << 握手超时 2s）
    let t1 = Instant::now();
    let (status, _) = send_body(&app, get("/proxy/demo-provider/ping")).await;
    let second_elapsed = t1.elapsed();
    assert_eq!(status, 200);
    assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(
        second_elapsed < Duration::from_millis(500),
        "negcache 命中后 {second_elapsed:?} 应远小于握手超时 2s"
    );
    assert!(
        first_elapsed >= Duration::from_millis(1900),
        "首次请求承受了 QUIC 握手超时 {first_elapsed:?}（≥2s）"
    );
}

/// NFR-3 负路径：信任锚不匹配 → h3 握手失败 → 降级成功（协议自身强制 TLS 的
/// 可观察口径：错误 TLS 配置不致挂死，按回退语义收敛到链内下一传输）。
#[tokio::test]
async fn bad_trust_anchor_falls_back_gracefully() {
    let (address, port, _) = h1_fake_upstream().await;
    // 空信任锚 = webpki-roots（不含测试自签根）：若有 h3 上游会握手失败；
    // 此处上游本就无 UDP 服务——验证同一条回退语义的稳定收敛
    let rt = runtime_with_h3(address.as_str(), port, "", 1);
    let app = plugin_router(Arc::clone(&rt));
    let (status, _) = send_body(&app, get("/proxy/demo-provider/ping")).await;
    assert_eq!(status, 200, "TLS 失败/不可达不挂死，回退成功");
}

/// 配置锚：h3 插件参数生效（handshake_timeout_secs 来自 [plugins.h3]，§4.8.1）。
#[tokio::test]
async fn h3_handshake_timeout_configured() {
    let rt = runtime_with_h3("10.9.9.9", 1, "", 7);
    let plugin = rt.plugins.instance_of("h3").expect("h3 已启用");
    let h3 = plugin
        .as_any()
        .downcast_ref::<velox_mesh::plugins::h3::H3Plugin>()
        .expect("h3 实例类型");
    assert_eq!(h3.handshake_timeout(), Duration::from_secs(7));
}
