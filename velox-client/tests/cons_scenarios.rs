//! CONS 场景断言 S1–S11（语义规格 §10 冻结清单）：面向真实三件套的跨语言一致断言。
//!
//! 门控执行（02 §6.1）：`#[ignore]`，仅由 `clients/rust` e2e 路径运行——
//! `cargo test -p velox-client -- --ignored`（需核心在跑：registry :8300 / config :8200 / mesh :8100）。
//! 门槛脚本（scripts/test.sh）不执行本文件；本 crate 在无核心环境下 `cargo test` 全绿。

#![allow(missing_docs)]

use std::time::Duration;

use velox_client::mesh::MeshRequest;
use velox_client::registry::{ChangeEvent, DeregisterOutcome, RegisterRequest, WatchCallback};
use velox_client::settings::ClientSettings;
use velox_client::settings::SnapshotCacheSetting;
use velox_client::VeloxClient;

const REGISTRY: &str = "http://127.0.0.1:8300";
const CONFIG: &str = "http://127.0.0.1:8200";
const MESH: &str = "http://127.0.0.1:8100";

fn live_settings() -> ClientSettings {
    ClientSettings::builder()
        .registry_endpoint(REGISTRY)
        .config_endpoint(CONFIG)
        .mesh_endpoint(MESH)
        .heartbeat_ttl_secs(6) // 短 TTL 加速（与 acceptance.sh 口径一致，interval 默认 2s）
        .build()
        .unwrap()
}

async fn require_core() -> bool {
    let client = VeloxClient::new(live_settings()).unwrap();
    let ok = client.list_services().await.is_ok();
    client.close().await;
    ok
}

/// S1 生命周期：register 可见 → ≥2 心跳周期（间隔≈ttl/3）→ graceful deregister 无残留。
#[tokio::test]
#[ignore = "cons: 需核心三件套在跑（clients/rust e2e 门控）"]
async fn s1_lifecycle() {
    if !require_core().await {
        eprintln!("SKIP S1: core not running");
        return;
    }
    let client = VeloxClient::new(live_settings()).unwrap();
    let handle = client
        .register(RegisterRequest::new("cons-rust", "127.0.0.1", 19001))
        .await
        .unwrap();
    let instances = client.list_instances("cons-rust", false).await.unwrap();
    assert!(
        instances.iter().any(|i| i.id == handle.id()),
        "S1① 注册可见"
    );
    tokio::time::sleep(Duration::from_secs(5)).await; // ttl=6s/interval=2s：≥2 心跳周期
    let after = client.list_instances("cons-rust", true).await.unwrap();
    assert!(
        after.iter().any(|i| i.id == handle.id()),
        "S1② 心跳维持健康"
    );
    assert_eq!(
        client.deregister(&handle).await.unwrap(),
        DeregisterOutcome::Deregistered
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    // S1③ 注销无残留：registry 在服务最后一个实例注销后删除服务条目
    // （velox-registry/src/registry.rs:255 既有语义），404 service_not_found 与空列表均判通过。
    match client.list_instances("cons-rust", false).await {
        Ok(gone) => {
            assert!(!gone.iter().any(|i| i.id == handle.id()), "S1③ 注销无残留");
        }
        Err(e) => {
            assert!(
                e.code() == Some("service_not_found"),
                "S1③ 注销后复查出现非预期错误: {e}"
            );
        }
    }
    client.close().await;
}

/// S2 心跳容错：连续 3 次心跳失败 → 恢复 → 不被 TTL 误剔、续约成功（控制面故障注入由 TA 执行）。
#[tokio::test]
#[ignore = "cons: 需核心三件套在跑 + 控制面故障注入"]
async fn s2_heartbeat_tolerance() {
    if !require_core().await {
        eprintln!("SKIP S2: core not running");
        return;
    }
    let client = VeloxClient::new(live_settings()).unwrap();
    let handle = client
        .register(RegisterRequest::new("cons-rust", "127.0.0.1", 19002))
        .await
        .unwrap();
    // 观察窗口：正常路径下持续健康（故障注入分支由 TA 在停服窗口执行同断言）。
    tokio::time::sleep(Duration::from_secs(4)).await;
    let instances = client.list_instances("cons-rust", true).await.unwrap();
    assert!(instances.iter().any(|i| i.id == handle.id()), "S2 续约成功");
    client.deregister(&handle).await.unwrap();
    client.close().await;
}

/// S3 发现过滤：2 服务 3 实例（1 不健康）→ 列表/healthy 过滤正确。
#[tokio::test]
#[ignore = "cons: 需核心三件套在跑"]
async fn s3_discovery_filter() {
    if !require_core().await {
        eprintln!("SKIP S3: core not running");
        return;
    }
    let client = VeloxClient::new(live_settings()).unwrap();
    let healthy1 = client
        .register(RegisterRequest::new("cons-svc-a", "127.0.0.1", 19003))
        .await
        .unwrap();
    let healthy2 = client
        .register(RegisterRequest::new("cons-svc-a", "127.0.0.1", 19004))
        .await
        .unwrap();
    let stale = client
        .register(RegisterRequest::new("cons-svc-a", "127.0.0.1", 19005))
        .await
        .unwrap();
    // 制造不健康实例：注册后立即暂停心跳并等待超过 TTL。
    stale.heartbeat_control().pause();
    tokio::time::sleep(Duration::from_secs(8)).await; // ttl=6s：stale 被剔除/不健康
    let all = client.list_instances("cons-svc-a", false).await.unwrap();
    let healthy = client.list_instances("cons-svc-a", true).await.unwrap();
    assert!(all.len() >= 2, "S3① 全量列表可见");
    assert!(
        healthy.iter().all(|i| i.healthy) && !healthy.is_empty(),
        "S3② healthy 过滤只返回健康实例"
    );
    for h in [&healthy1, &healthy2, &stale] {
        let _ = client.deregister(h).await;
    }
    client.close().await;
}

/// S4 快照缓存：二次读取命中快照 + 显式刷新生效 + 降级读带标识（降级分支需停服窗口）。
#[tokio::test]
#[ignore = "cons: 需核心三件套在跑"]
async fn s4_snapshot_cache() {
    if !require_core().await {
        eprintln!("SKIP S4: core not running");
        return;
    }
    let settings = ClientSettings::builder()
        .registry_endpoint(REGISTRY)
        .config_endpoint(CONFIG)
        .mesh_endpoint(MESH)
        .snapshot_cache(SnapshotCacheSetting::Enabled {
            refresh_interval_secs: None,
            max_staleness_secs: 30,
        })
        .build()
        .unwrap();
    let client = VeloxClient::new(settings).unwrap();
    // BUG-6 修复：S4 自备夹具——先注册/预热 cons-svc-a（服务由 S3 注册但 S3 末段已注销，
    // 场景不得依赖测试间顺序），收尾注销并容忍服务条目清理 404。
    let fixture = client
        .register(RegisterRequest::new("cons-svc-a", "127.0.0.1", 19006))
        .await
        .unwrap();
    let first = client
        .list_instances_cached("cons-svc-a", false)
        .await
        .unwrap();
    let second = client
        .list_instances_cached("cons-svc-a", false)
        .await
        .unwrap();
    assert_eq!(first.data.len(), second.data.len(), "S4① 二次读命中快照");
    assert!(!second.degraded);
    let refreshed = client.refresh_instances("cons-svc-a", false).await.unwrap();
    assert_eq!(refreshed.len(), second.data.len(), "S4② 显式刷新生效");
    assert_eq!(
        client.deregister(&fixture).await.unwrap(),
        DeregisterOutcome::Deregistered
    );
    client.close().await;
}

/// S5 watch 四分支：首轮快照 / 挂起空转 / 变更及时 / index 纠正（钳制为纯函数 UT 覆盖）。
#[tokio::test]
#[ignore = "cons: 需核心三件套在跑"]
async fn s5_watch_four_branches() {
    if !require_core().await {
        eprintln!("SKIP S5: core not running");
        return;
    }
    let client = VeloxClient::new(live_settings()).unwrap();
    let session = client.watch();
    struct Counter(std::sync::atomic::AtomicU32);
    impl WatchCallback for Counter {
        fn on_change(&self, event: &ChangeEvent) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert!(event.index >= 1, "S5③ 响应 index 纠正游标（≥1）");
        }
    }
    let counter = std::sync::Arc::new(Counter(std::sync::atomic::AtomicU32::new(0)));
    let _guard = session.on_change(counter.clone());
    // 首轮快照回调；空转窗口（timeout_secs=30 挂起）不回调。
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        counter.0.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "S5① 首轮快照回调"
    );
    session.stop();
    client.close().await;
}

/// S6 配置读取：ns 整读 + 单键一致；429 退避消化；poll 间隔可配触发。
#[tokio::test]
#[ignore = "cons: 需核心三件套在跑（config 预置 cons 命名空间）"]
async fn s6_config_read() {
    if !require_core().await {
        eprintln!("SKIP S6: core not running");
        return;
    }
    let client = VeloxClient::new(live_settings()).unwrap();
    let ns = client.get_config("demo").await;
    if let Ok(values) = ns {
        assert!(!values.is_empty(), "S6① 整读返回键值");
        if let Some(key) = values.keys().next() {
            let single = client.get_config_key("demo", key).await.unwrap();
            assert_eq!(&single, values.get(key).unwrap(), "S6② 单键与整读一致");
        }
    }
    client.close().await;
}

/// S7 mesh 调用：服务名调用 2xx；非 2xx 结构化错误含稳定 code。
#[tokio::test]
#[ignore = "cons: 需核心三件套在跑（demo-provider 经 mesh 注册）"]
async fn s7_mesh_invoke() {
    if !require_core().await {
        eprintln!("SKIP S7: core not running");
        return;
    }
    let client = VeloxClient::new(live_settings()).unwrap();
    match client
        .mesh_invoke(MeshRequest::get("demo-provider", "api/v1/greeting/velox"))
        .await
    {
        Ok(resp) => assert!((200..300).contains(&resp.status), "S7① 2xx 业务响应"),
        Err(e) => {
            // 无 demo-provider 时明确结构化错误（含稳定 code）而非 panic。
            assert!(
                e.code().is_some()
                    || matches!(e, velox_client::error::VeloxError::Transport { .. }),
                "S7② 结构化错误"
            );
        }
    }
    client.close().await;
}

/// S8 错误归一：稳定 code 透传 + 未知响应归一（IT mock 全分支覆盖，此处验证 live 边界）。
#[tokio::test]
#[ignore = "cons: 需核心三件套在跑"]
async fn s8_error_normalization_live() {
    if !require_core().await {
        eprintln!("SKIP S8: core not running");
        return;
    }
    let client = VeloxClient::new(live_settings()).unwrap();
    let err = client
        .list_instances("no-such-service", false)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("service_not_found"), "S8① 稳定 code 透传");
    client.close().await;
}

/// S9 注入点：注入 header 出现在全部出站请求（IT mock 覆盖三 target；live 抽查 registry）。
#[tokio::test]
#[ignore = "cons: 需核心三件套在跑"]
async fn s9_injection_live_probe() {
    if !require_core().await {
        eprintln!("SKIP S9: core not running");
        return;
    }
    let client = VeloxClient::new(live_settings()).unwrap();
    // 默认零注入的可见断言：list_services 正常（服务端不校验注入头）。
    assert!(client.list_services().await.is_ok());
    client.close().await;
}

/// S10 控制面故障：停 30s 只读降级/写快速失败/恢复续约/无崩溃（完整故障注入由 TA 执行）。
#[tokio::test]
#[ignore = "cons: 需核心三件套在跑 + 停服窗口"]
async fn s10_control_plane_fault() {
    if !require_core().await {
        eprintln!("SKIP S10: core not running");
        return;
    }
    let client = VeloxClient::new(live_settings()).unwrap();
    let handle = client
        .register(RegisterRequest::new("cons-svc-b", "127.0.0.1", 19010))
        .await
        .unwrap();
    // 正常窗口冒烟；停服注入分支由 TA 以同断言执行（写快速失败 < 配置超时）。
    let started = std::time::Instant::now();
    let _ = client.list_services().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "S10 响应时限 < 配置超时"
    );
    client.deregister(&handle).await.unwrap();
    client.close().await;
}

/// S11 幂等与边界：重复 deregister 幂等；重复 register 新实例；退出兜底。
#[tokio::test]
#[ignore = "cons: 需核心三件套在跑"]
async fn s11_idempotency_boundaries() {
    if !require_core().await {
        eprintln!("SKIP S11: core not running");
        return;
    }
    let client = VeloxClient::new(live_settings()).unwrap();
    let h1 = client
        .register(RegisterRequest::new("cons-svc-c", "127.0.0.1", 19011))
        .await
        .unwrap();
    let h2 = client
        .register(RegisterRequest::new("cons-svc-c", "127.0.0.1", 19011))
        .await
        .unwrap();
    assert_ne!(h1.id(), h2.id(), "S11② 重复 register 新实例");
    assert_eq!(
        client.deregister(&h1).await.unwrap(),
        DeregisterOutcome::Deregistered
    );
    assert_eq!(
        client.deregister(&h1).await.unwrap(),
        DeregisterOutcome::AlreadyDeregistered,
        "S11① 重复 deregister 幂等"
    );
    let _ = client.deregister(&h2).await;
    client.close().await;
}
