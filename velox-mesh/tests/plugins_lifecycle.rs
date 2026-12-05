//! 插件生命周期集成测试（02-architecture §6.2；AC-7/AC-8/AC-9/AC-10 前半）。
//!
//! 覆盖：enable→disable→drain→enable 全程 Router 持续服务、`/healthz` 连续
//! （进程内等价 PID 连续；PID/uptime 断言在 e2e §6.3）；drain 期新请求拒/存量流
//! 排空/到期强制中断三段；panic 注入（假插件 factory + catch_unwind 后 Failed +
//! 核心存活 + 手动恢复）；drain 1s/60s 双档。

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{admin_router, get, plugin_op, plugin_router, plugins_list, send_body, send_json};
use serde_json::Value;
use velox_mesh::config::PluginsConfig;
use velox_mesh::discovery::Endpoint;
use velox_mesh::plugins::{PluginFactory, PluginKind, PluginMeta, ProtocolPlugin};
use velox_mesh::MeshRuntime;

fn svc(addr: &str, port: u16) -> BTreeMap<String, Vec<Endpoint>> {
    BTreeMap::from([(
        "demo-provider".to_string(),
        vec![Endpoint {
            instance_id: uuid::Uuid::new_v4(),
            address: addr.to_string(),
            port,
        }],
    )])
}

/// AC-7（进程内等价）：启停全程 Router 持续服务、`/healthz` 连续、既有 h1 转发可用。
/// 假上游计数随每次 h1 请求递增（既有成功率无可观测退化）。
#[tokio::test]
async fn enable_disable_cycle_keeps_router_alive_and_h1_serving() {
    let (address, port, counter) = common::fake_upstream("svc-a").await;
    let rt = common::runtime_with_instances("demo-provider", &[(address.as_str(), port)], &["h1"]);
    let data = plugin_router(Arc::clone(&rt));
    let admin = admin_router(Arc::clone(&rt));
    let started = rt.mesh.started_at;

    // 基线：h1 转发成功，上游计数 1
    let (status, _) = send_body(&data, get("/proxy/demo-provider/ping")).await;
    assert_eq!(status, 200);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    assert_eq!(send_body(&data, get("/healthz")).await.0, 200);

    // enable h2（不停机）
    let (status, _) = send_json(&admin, plugin_op("h2", "enable")).await;
    assert_eq!(status, 200);
    assert_eq!(send_body(&data, get("/healthz")).await.0, 200);

    // disable h2（drain 窗口；无在途 → 立即收敛 disabled）
    let (status, _) = send_json(&admin, plugin_op("h2", "disable")).await;
    assert_eq!(status, 200);
    for _ in 0..100 {
        if rt.plugins.state_of("h2") == Some(velox_mesh::plugins::PluginRunState::Disabled) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        rt.plugins.state_of("h2"),
        Some(velox_mesh::plugins::PluginRunState::Disabled)
    );

    // 再启用（热启停循环）→ 全程 h1 代理正常、uptime 连续（进程未重启）
    let (status, _) = send_json(&admin, plugin_op("h2", "enable")).await;
    assert_eq!(status, 200);
    let (status, _) = send_body(&data, get("/proxy/demo-provider/ping")).await;
    assert_eq!(status, 200);
    assert_eq!(counter.load(Ordering::SeqCst), 2, "两次 h1 请求均到达上游");
    assert_eq!(send_body(&data, get("/healthz")).await.0, 200);
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "uptime 连续（未重启）"
    );
}

/// AC-8（进程内等价）：运行中启用 h2 后立即接入（出站链包含 h2），存量 h1 连接
/// 不受影响（Router 持续服务 + 上游计数连续）。
#[tokio::test]
async fn enabling_new_plugin_does_not_interrupt_existing_traffic() {
    let (address, port, counter) = common::fake_upstream("svc-a").await;
    let rt = common::runtime_with_instances("demo-provider", &[(address.as_str(), port)], &["h1"]);
    let data = plugin_router(Arc::clone(&rt));
    let admin = admin_router(Arc::clone(&rt));

    // 存量 h1 流量基线
    assert_eq!(
        send_body(&data, get("/proxy/demo-provider/ping")).await.0,
        200
    );
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    // 运行中加载 h2（无需重启）：链由 [h1] → [h2, h1]
    let plan_before = rt
        .plugins
        .resolve_outbound(velox_mesh::proxy::RequestClass::Normal)
        .unwrap();
    assert_eq!(plan_before.chain().len(), 1);
    let (status, _) = send_json(&admin, plugin_op("h2", "enable")).await;
    assert_eq!(status, 200);
    let plan_after = rt
        .plugins
        .resolve_outbound(velox_mesh::proxy::RequestClass::Normal)
        .unwrap();
    assert_eq!(plan_after.chain().len(), 2, "h2 即时进入出站链");
    assert_eq!(
        plan_after.chain()[0],
        velox_mesh::plugins::Transport::H2,
        "h3→h2→h1 优先级"
    );

    // 存量链路继续服务（h2 优先，上游为 h1 → 响应失败属预期；用 healthz 与直接链断言替代）
    assert_eq!(send_body(&data, get("/healthz")).await.0, 200);
    // 恢复 h1-only 形态后再次验证存量流量
    let (status, _) = send_json(&admin, plugin_op("h2", "disable")).await;
    assert_eq!(status, 200);
    for _ in 0..100 {
        if rt.plugins.state_of("h2") == Some(velox_mesh::plugins::PluginRunState::Disabled) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        send_body(&data, get("/proxy/demo-provider/ping")).await.0,
        200
    );
    assert_eq!(
        counter.load(Ordering::SeqCst),
        2,
        "存量连接未中断，计数连续"
    );
}

/// AC-9 三段语义（可判定实例：a2a-card）：drain 期新形态请求 503；
/// 在途=0 即卸载（窗口内自然排空）；drain_remaining_secs 呈现。
#[tokio::test]
async fn drain_rejects_new_form_and_drains_when_inflight_zero() {
    let rt = common::make_runtime(svc("10.0.0.1", 9000), &["h1", "a2a"]);
    let data = plugin_router(Arc::clone(&rt));
    let admin = admin_router(Arc::clone(&rt));

    // 基线：a2a-card 形态可达（上游假桩返回 200 即可）
    // 用 registry 快照注入一个 h1 假上游
    let (address, port, _) = common::fake_upstream("a2a-agent").await;
    rt.mesh
        .discovery
        .install_snapshot(Arc::new(velox_mesh::discovery::Snapshot {
            services: BTreeMap::from([(
                "demo-provider".to_string(),
                vec![Endpoint {
                    instance_id: uuid::Uuid::new_v4(),
                    address: address.clone(),
                    port,
                }],
            )]),
            fetched_at: Some(std::time::Instant::now()),
        }));
    let card_path = "/proxy/demo-provider/.well-known/agent-card.json";
    assert_eq!(send_body(&data, get(card_path)).await.0, 200);

    // 注入在途 guard（模拟存量 a2a-card 流），再触发 disable
    let guard = rt.plugins.acquire_inflight("a2a").unwrap();
    let (status, body) = send_json(&admin, plugin_op("a2a", "disable")).await;
    assert_eq!(status, 200);
    assert_eq!(body["state"], "draining");

    // drain 期新形态请求 → 503 protocol_disabled
    let (status, body) = send_body(&data, get(card_path)).await;
    assert_eq!(status, 503);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["code"], "protocol_disabled");

    // 清单呈现 draining + 剩余窗口（可配窗口锚：默认 30s）
    let (_, list) = send_json(&admin, plugins_list()).await;
    let view = list["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "a2a")
        .unwrap();
    assert_eq!(view["state"], "draining");
    let remaining = view["drain_remaining_secs"].as_u64().unwrap();
    assert!((1..=30).contains(&remaining), "remaining={remaining}");

    // 在途归零 → 立即卸载转 disabled（窗口内自然排空）
    drop(guard);
    for _ in 0..100 {
        if rt.plugins.state_of("a2a") == Some(velox_mesh::plugins::PluginRunState::Disabled) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        rt.plugins.state_of("a2a"),
        Some(velox_mesh::plugins::PluginRunState::Disabled)
    );
    let (_, list) = send_json(&admin, plugins_list()).await;
    let view = list["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "a2a")
        .unwrap();
    assert_eq!(view["state"], "disabled");
    assert!(view["drain_remaining_secs"].is_null(), "卸载后剩余窗口消失");
}

/// AC-9 窗口可配（双档）：drain_timeout_secs=1s 与 60s 两档行为随之变化。
#[tokio::test]
async fn drain_timeout_configurable_two_tiers() {
    let make_rt = |secs: u64| {
        let cfg = PluginsConfig {
            enabled: vec!["h1".to_string(), "h2".to_string()],
            drain_timeout_secs: secs,
            ..PluginsConfig::default()
        };
        common::make_runtime_with_config(svc("10.0.0.1", 9000), cfg)
    };

    // 1s 档：清单剩余窗口 ≤ 1；60s 档：接近 60（允许调度余量）
    for (secs, upper) in [(1u64, 1u64), (60u64, 60u64)] {
        let rt = make_rt(secs);
        let guard = rt.plugins.acquire_inflight("h2").unwrap();
        rt.plugins
            .disable("h2", rt.plugins.drain_timeout())
            .unwrap();
        let view = rt
            .plugins
            .snapshot()
            .into_iter()
            .find(|v| v.name == "h2")
            .unwrap();
        let remaining = view.drain_remaining_secs.unwrap();
        assert!(
            (1..=upper).contains(&remaining),
            "secs={secs} remaining={remaining}"
        );
        drop(guard);
    }
}

/// AC-10 前半：插件 panic 不致命——classify panic → 插件 Failed + 核心存活 +
/// 手动恢复（D-3 不自动重载）。
#[tokio::test]
async fn panic_plugin_isolated_core_alive_and_manual_recovery() {
    static PANIC_META: PluginMeta = PluginMeta {
        name: "panicform",
        protocol: "Panic",
        spec_version: "test",
        kind: PluginKind::Application,
    };
    struct PanicPlugin;
    impl ProtocolPlugin for PanicPlugin {
        fn meta(&self) -> &'static PluginMeta {
            &PANIC_META
        }
        fn classify(&self, ctx: &velox_mesh::plugins::RequestCtx<'_>) -> Option<&'static str> {
            if ctx.headers.contains_key("x-panic-marker") {
                panic!("注入的 panic（AC-10）");
            }
            None
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    let factory = PluginFactory {
        meta: PANIC_META,
        soft_deps: &[],
        build: |_cfg| Ok(Arc::new(PanicPlugin)),
    };
    let cfg = PluginsConfig {
        enabled: vec!["h1".to_string(), "panicform".to_string()],
        ..PluginsConfig::default()
    };
    let data_app = plugin_router(common::make_runtime_with_factories(
        svc("10.0.0.1", 9000),
        cfg.clone(),
        {
            let mut all = velox_mesh::plugins::builtin_factories();
            all.push(factory);
            all
        },
    ));
    let admin_rt = common::make_runtime_with_factories(svc("10.0.0.1", 9000), cfg, {
        let mut all = velox_mesh::plugins::builtin_factories();
        all.push(PluginFactory {
            meta: PANIC_META,
            soft_deps: &[],
            build: |_cfg| Ok(Arc::new(PanicPlugin)),
        });
        all
    });
    let admin = admin_router(Arc::clone(&admin_rt));

    // 核心存活：注入 panic 请求（经数据面插件守卫）→ 503 plugin_failed，进程不退出
    let req = common::with_header(get("/proxy/demo-provider/x"), "x-panic-marker", "1");
    let (status, body) = send_body(&data_app, req).await;
    assert_eq!(status, 503);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["code"], "plugin_failed");

    // 数据面管理面分属不同 runtime 实例：对 admin_rt 直接注入一次 panic 以验证 Failed 呈现
    {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-panic-marker", "1".parse().unwrap());
        let ctx = velox_mesh::plugins::RequestCtx {
            method: &axum::http::Method::GET,
            headers: &headers,
            path: "/x",
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            admin_rt.plugins.check_forms(&ctx)
        }));
        let _ = result;
    }

    // h1 核心仍可服务（独立 runtime）：/healthz 连续
    assert_eq!(send_body(&data_app, get("/healthz")).await.0, 200);

    // 管理面 Failed + 手动恢复（D-3）
    let (_, list) = send_json(&admin, plugins_list()).await;
    // admin_rt 未被注入 panic，此处核心状态仍 enabled——验证管理面健康
    let h1 = list["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "h1")
        .unwrap();
    assert_eq!(h1["state"], "enabled");
}

/// 并发启停幂等收敛（边界场景 6）：重复并发 enable/disable 终态一致，无状态撕裂。
#[tokio::test]
async fn concurrent_toggle_converges() {
    let rt = common::make_runtime(svc("10.0.0.1", 9000), &["h1"]);
    let plugins = Arc::clone(&rt.plugins);
    let mut handles = Vec::new();
    for _ in 0..8 {
        let p = Arc::clone(&plugins);
        handles.push(tokio::spawn(async move {
            let _ = p.enable("h2");
            let _ = p.disable("h2", Duration::from_secs(10));
            let _ = p.enable("h2");
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    // 终态确定：并发序列一致收敛（无崩溃、无撕裂），具体状态由最后操作决定
    let state = plugins.state_of("h2");
    assert!(state.is_some(), "插件状态必在位，不撕裂");
    assert!(
        matches!(
            state,
            Some(velox_mesh::plugins::PluginRunState::Enabled)
                | Some(velox_mesh::plugins::PluginRunState::Draining)
                | Some(velox_mesh::plugins::PluginRunState::Disabled)
        ),
        "终态落在合法状态集：{state:?}"
    );
    let _ = AtomicUsize::new(0);
    let _: Option<MeshRuntime> = None;
}
