//! 管理面插件清单与启停集成测试（02-architecture §6.2；AC-1/AC-4/AC-10 后半/
//! AC-11 版本半边/AC-12）。
//!
//! 覆盖：默认启动清单 5 条目同构 + h1 enabled；字段 snake_case；enable/disable
//! 幂等与 409/404/500 错误码；h3 `inbound: "not_delivered"`；grpc/a2a-card 形态
//! 503 `protocol_disabled`；`[plugins.versions]` 声明一致态（清单 spec_version =
//! 声明值，TC-1.2 版本半边集成落点；失配态在 §6.1 单测覆盖——进程拒绝启动无
//! 运行时可观测面）。

mod common;

use std::collections::BTreeMap;

use common::{
    admin_router, get, plugin_op, plugin_router, plugins_list, post, runtime_with_instances,
    send_body, send_json,
};
use serde_json::Value;
use velox_mesh::config::PluginsConfig;

fn svc(addr: &str, port: u16) -> BTreeMap<String, Vec<velox_mesh::discovery::Endpoint>> {
    let endpoints = vec![velox_mesh::discovery::Endpoint {
        instance_id: uuid::Uuid::new_v4(),
        address: addr.to_string(),
        port,
    }];
    BTreeMap::from([("demo-provider".to_string(), endpoints)])
}

/// AC-1（§9.4 可测定义）+ AC-12：默认配置清单恰好 5 条目、同构字段集、h1 enabled。
#[tokio::test]
async fn default_list_five_entries_isomorphic_h1_enabled() {
    let rt = common::make_runtime(svc("10.0.0.1", 9000), &["h1"]);
    let app = admin_router(rt);
    let (status, body) = send_json(&app, plugins_list()).await;
    assert_eq!(status, 200);
    let plugins = body["plugins"].as_array().expect("plugins 数组");
    assert_eq!(plugins.len(), 5, "恰好 5 条目（h1/h2/h3/a2a/mcp）");

    // 字段集同构（全部条目共享同一字段序/值域，AC-1）
    let expected_fields = [
        "name",
        "protocol",
        "spec_version",
        "kind",
        "state",
        "inbound",
        "outbound",
        "degradations",
        "failure_reason",
        "drain_remaining_secs",
    ];
    let names: Vec<&str> = plugins
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    // §4.2.4：管理面清单按 BTreeMap 序稳定输出（字母序），与工厂注册顺序无关
    assert_eq!(
        names,
        vec!["a2a", "h1", "h2", "h3", "mcp"],
        "清单顺序稳定（BTreeMap 序）"
    );
    for p in plugins {
        for field in expected_fields {
            assert!(
                p.get(field).is_some(),
                "字段缺失 {} in {}",
                field,
                p["name"]
            );
        }
        assert!(p["name"].is_string());
        assert!(matches!(
            p["state"].as_str(),
            Some("enabled" | "disabled" | "draining" | "failed")
        ));
        assert!(matches!(
            p["inbound"].as_str(),
            Some("enabled" | "disabled" | "not_delivered")
        ));
    }

    // h1 默认启用；其余 disabled（AC-11 零配置默认集）
    let by_name = |n: &str| plugins.iter().find(|p| p["name"] == n).unwrap();
    let h1 = by_name("h1");
    assert_eq!(h1["state"], "enabled");
    assert_eq!(h1["kind"], "transport");
    assert_eq!(h1["inbound"], "enabled", "h1 入站恒 enabled（N5 口径）");
    assert_eq!(h1["outbound"], "enabled");
    for n in ["h2", "h3", "a2a", "mcp"] {
        assert_eq!(by_name(n)["state"], "disabled", "{n} 默认 disabled");
    }
    // 版本锚（AC-12/TC-1.2：编译期 spec_version 呈现）
    assert_eq!(by_name("h2")["spec_version"], "RFC 9113");
    assert_eq!(by_name("h3")["spec_version"], "RFC 9114 (QUIC RFC 9000)");
    assert_eq!(by_name("a2a")["protocol"], "A2A");
    assert_eq!(by_name("mcp")["spec_version"], "2026-07-28");
}

/// AC-4：h3 入站恒 not_delivered；出站随插件状态（如实标注不虚报）。
#[tokio::test]
async fn h3_inbound_not_delivered_truthfully() {
    let rt = common::make_runtime(svc("10.0.0.1", 9000), &["h1", "h3"]);
    let app = admin_router(rt);
    let (_, body) = send_json(&app, plugins_list()).await;
    let h3 = body["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "h3")
        .unwrap();
    assert_eq!(h3["state"], "enabled");
    assert_eq!(h3["inbound"], "not_delivered", "AC-4：入站未交付如实标注");
    assert_eq!(h3["outbound"], "enabled");
    assert!(
        h3["degradations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "inbound:not_delivered"),
        "h3 恒附降级标注"
    );
    // h2 恒附 TLS ALPN 标注（Q1 如实）
    let h2 = body["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "h2")
        .unwrap();
    assert_eq!(h2["state"], "disabled");
    assert!(h2["degradations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d == "tls_alpn_h2:not_delivered"));
}

/// AC-12：启用集合降级标注（Q5）——a2a 启用而 h2 未启用 → 降级标注在管理面可见。
#[tokio::test]
async fn a2a_soft_dep_degradation_when_h2_missing() {
    let rt = common::make_runtime(svc("10.0.0.1", 9000), &["h1", "a2a"]);
    let app = admin_router(rt);
    let (_, body) = send_json(&app, plugins_list()).await;
    let a2a = body["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "a2a")
        .unwrap();
    assert_eq!(a2a["state"], "enabled");
    assert!(
        a2a["degradations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "grpc_binding_unavailable:h2_disabled"),
        "Q5：h2 缺位 → a2a 降级标注（AC-5 后半的管理面呈现）"
    );
}

/// AC-10 后半：grpc 形态（h2 未启用）与 a2a-card 形态（a2a 未启用）→ 503
/// `protocol_disabled`（稳定 code + message，不挂死）。
#[tokio::test]
async fn form_guards_reject_with_stable_code() {
    let rt = runtime_with_instances("demo-provider", &[("10.0.0.1", 9000)], &["h1"]);
    let app = plugin_router(rt);

    // grpc 形态（content-type application/grpc*）
    let req = common::with_header(
        post("/proxy/demo-provider/call", "{}"),
        "content-type",
        "application/grpc+proto",
    );
    let (status, body) = send_body(&app, req).await;
    assert_eq!(status, 503, "grpc 形态在 h2 未启用时拒绝");
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["code"], "protocol_disabled");
    assert!(value["message"].is_string());

    // a2a-card 形态（rest 路径精确命中）
    let (status, body) = send_body(
        &app,
        get("/proxy/demo-provider/.well-known/agent-card.json"),
    )
    .await;
    assert_eq!(status, 503, "a2a-card 形态在 a2a 未启用时拒绝");
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["code"], "protocol_disabled");
}

/// 管理面启停幂等收敛（§4.7.1）：enable×2 no-op、disable×2 收敛、404/409 码。
#[tokio::test]
async fn admin_enable_disable_idempotency() {
    let rt = common::make_runtime(svc("10.0.0.1", 9000), &["h1"]);
    let admin = admin_router(rt);

    // enable h2：200 enabled
    let (status, body) = send_json(&admin, plugin_op("h2", "enable")).await;
    assert_eq!(status, 200);
    assert_eq!(body["name"], "h2");
    assert_eq!(body["state"], "enabled");
    // enable ×2：幂等 no-op 仍 200 enabled
    let (status, body) = send_json(&admin, plugin_op("h2", "enable")).await;
    assert_eq!(status, 200);
    assert_eq!(body["state"], "enabled");

    // disable：200 draining
    let (status, body) = send_json(&admin, plugin_op("h2", "disable")).await;
    assert_eq!(status, 200);
    assert_eq!(body["state"], "draining");
    // disable ×2：保持原 deadline（仍 draining）
    let (status, body) = send_json(&admin, plugin_op("h2", "disable")).await;
    assert_eq!(status, 200);
    assert_eq!(body["state"], "draining");
    // enable during draining：409 plugin_draining（唯一非幂等入口）
    let (status, body) = send_json(&admin, plugin_op("h2", "enable")).await;
    assert_eq!(status, 409);
    assert_eq!(body["code"], "plugin_draining");

    // 未知插件：404 plugin_not_found
    let (status, body) = send_json(&admin, plugin_op("bogus", "enable")).await;
    assert_eq!(status, 404);
    assert_eq!(body["code"], "plugin_not_found");
    let (status, body) = send_json(&admin, plugin_op("bogus", "disable")).await;
    assert_eq!(status, 404);
    assert_eq!(body["code"], "plugin_not_found");

    // disable 已 disabled：200 disabled（幂等 no-op）
    let (status, body) = send_json(&admin, plugin_op("h3", "disable")).await;
    assert_eq!(status, 200);
    assert_eq!(body["state"], "disabled");
}

/// 管理面 500 `plugin_start_failed`：实例构建/初始化失败 → failed + failure_reason。
#[tokio::test]
async fn admin_start_failure_yields_500_and_failed_state() {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::Arc;
    use velox_mesh::plugins::{PluginFactory, PluginKind, PluginMeta, ProtocolPlugin};

    /// start 必败的假插件（模拟 h3 UDP bind 失败/TLS 配置错误，§4.9.1）。
    struct StartFailPlugin;
    static META: PluginMeta = PluginMeta {
        name: "startfail",
        protocol: "StartFail",
        spec_version: "test",
        kind: PluginKind::Application,
    };
    impl ProtocolPlugin for StartFailPlugin {
        fn meta(&self) -> &'static PluginMeta {
            &META
        }
        fn start(&self) -> Result<(), String> {
            Err("模拟：UDP bind 失败".to_string())
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    let factory = PluginFactory {
        meta: META,
        soft_deps: &[],
        build: |_cfg| Ok(Arc::new(StartFailPlugin)),
    };
    let cfg = PluginsConfig {
        enabled: vec!["h1".to_string()],
        ..PluginsConfig::default()
    };
    let rt = common::make_runtime_with_factories(svc("10.0.0.1", 9000), cfg, {
        let mut all = velox_mesh::plugins::builtin_factories();
        all.push(factory);
        all
    });
    let admin = admin_router(rt);

    let (status, body) = send_json(&admin, plugin_op("startfail", "enable")).await;
    assert_eq!(status, 500, "enable 失败 → 500 plugin_start_failed");
    assert_eq!(body["code"], "plugin_start_failed");
    assert!(body["message"].as_str().unwrap().contains("UDP bind"));

    // 插件置 failed 且管理面可见（含 failure_reason，D-3 不自动重载）
    let (_, list) = send_json(&admin, plugins_list()).await;
    let view = list["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "startfail")
        .unwrap();
    assert_eq!(view["state"], "failed");
    assert!(view["failure_reason"]
        .as_str()
        .unwrap()
        .contains("UDP bind"));

    // 核心不受影响：既有插件状态正常
    let h1 = list["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "h1")
        .unwrap();
    assert_eq!(h1["state"], "enabled");
    let _ = catch_unwind(AssertUnwindSafe(|| ()));
}

/// AC-11 版本半边（TC-1.2 集成落点）：声明一致 → 启动成功且清单 spec_version =
/// 编译期锚值；声明-校验使「声明值 == 呈现值」可判定。
#[tokio::test]
async fn version_declaration_consistent_startup_and_spec_version_visible() {
    let cfg = PluginsConfig {
        enabled: vec!["h1".to_string(), "h2".to_string()],
        versions: BTreeMap::from([
            ("h2".to_string(), "RFC 9113".to_string()),
            ("mcp".to_string(), "2026-07-28".to_string()),
        ]),
        ..PluginsConfig::default()
    };
    // 一致声明：注册表构建成功（失配态在 config 单测 fail-fast 覆盖）
    let rt = common::make_runtime_with_config(svc("10.0.0.1", 9000), cfg);
    let app = admin_router(rt);
    let (_, body) = send_json(&app, plugins_list()).await;
    let plugins = body["plugins"].as_array().unwrap();
    let h2 = plugins.iter().find(|p| p["name"] == "h2").unwrap();
    assert_eq!(h2["state"], "enabled", "声明集合生效（AC-11 启用半边）");
    assert_eq!(
        h2["spec_version"], "RFC 9113",
        "管理面呈现 = 声明值（无虚报态）"
    );
    let mcp = plugins.iter().find(|p| p["name"] == "mcp").unwrap();
    assert_eq!(mcp["spec_version"], "2026-07-28");
}

/// 既有管理面端点零改动（§4.7.3）：routes/status/healthz 照常工作。
#[tokio::test]
async fn legacy_admin_endpoints_unchanged() {
    let rt = runtime_with_instances("demo-provider", &[("10.0.0.1", 9000)], &["h1"]);
    let app = admin_router(rt);
    let (status, _) = send_json(&app, get("/api/v1/mesh/routes")).await;
    assert_eq!(status, 200);
    let (status, body) = send_json(&app, get("/api/v1/mesh/status")).await;
    assert_eq!(status, 200);
    assert!(body["uptime_secs"].is_u64());
    let (status, _) = send_body(&app, get("/healthz")).await;
    assert_eq!(status, 200);
}
