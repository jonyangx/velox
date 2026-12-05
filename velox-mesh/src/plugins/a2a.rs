//! A2A 应用协议插件（A2A 1.0 = 1.0.0，含 1.0.1 MIME 修正；KD-2/KD-7，
//! 02-architecture §4.4.1）。
//!
//! v1 职责（透明代理零语义增值）：①管理面能力呈现（含软依赖降级标注 Q5）；
//! ②自描述形态守卫（agent card 发现路径）；③透传保真的验收责任主体
//! （SSE 不断流 / `application/a2a+json` MIME 不改写由核心流式/透传行为保证，
//! 用例锁定）。gRPC 绑定走 grpc 形态守卫 + h2 传输；h2 未启用时降级标注 +
//! 稳定错误（AC-5 后半），JSON-RPC/REST 绑定不受影响。

use std::sync::Arc;

use crate::plugins::{
    PluginFactory, PluginKind, PluginMeta, RequestCtx, A2A_CARD_PATH, FORM_A2A_CARD,
};

pub(crate) static A2A_META: PluginMeta = PluginMeta {
    name: crate::plugins::PLUGIN_A2A,
    protocol: "A2A",
    spec_version: "1.0.0 (2026-03-12, 含 1.0.1 MIME 修正)",
    kind: PluginKind::Application,
};

/// A2A 插件实例（无自有资源：透明代理语义由核心转发管线承载）。
#[derive(Debug, Default)]
pub struct A2aPlugin;

pub(crate) fn factory() -> PluginFactory {
    PluginFactory {
        meta: A2A_META,
        soft_deps: &["h2"], // 软依赖 h2（Q5）：gRPC 绑定唯一可用传输
        build: |_cfg| Ok(Arc::new(A2aPlugin)),
    }
}

impl super::ProtocolPlugin for A2aPlugin {
    fn meta(&self) -> &'static PluginMeta {
        &A2A_META
    }

    /// 软依赖 h2（Q5）：未加载 h2 时仅 JSON-RPC/REST 绑定可用，管理面如实标注降级。
    fn soft_deps(&self) -> &'static [&'static str] {
        &["h2"]
    }

    /// 形态匹配（§4.4.1）：Agent Card 发现路径精确命中（rest 归一化后）。
    /// 未启用/Draining 时该路径请求 → `503 protocol_disabled`（AC-9 可判定实例之一）。
    fn classify(&self, ctx: &RequestCtx<'_>) -> Option<&'static str> {
        (ctx.path == A2A_CARD_PATH).then_some(FORM_A2A_CARD)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::ProtocolPlugin;
    use axum::http::{HeaderMap, Method};

    fn ctx_for(path: &str) -> (Method, HeaderMap, String) {
        (Method::GET, HeaderMap::new(), path.to_string())
    }

    fn classify_on(plugin: &A2aPlugin, path: &str) -> Option<&'static str> {
        let (m, h, p) = ctx_for(path);
        let ctx = RequestCtx {
            method: &m,
            headers: &h,
            path: &p,
        };
        plugin.classify(&ctx)
    }

    #[test]
    fn agent_card_path_exact_match() {
        let plugin = A2aPlugin;
        assert_eq!(
            classify_on(&plugin, "/.well-known/agent-card.json"),
            Some(FORM_A2A_CARD)
        );
        // 归一化口径外的近似路径不命中（精确匹配）
        assert_eq!(
            classify_on(&plugin, "/.well-known/agent-card.json/extra"),
            None
        );
        assert_eq!(classify_on(&plugin, "/.well-known/agent-card"), None);
        assert_eq!(classify_on(&plugin, "/"), None);
        assert_eq!(classify_on(&plugin, ""), None);
    }

    #[test]
    fn metadata_anchors() {
        assert_eq!(A2A_META.name, "a2a");
        assert_eq!(A2A_META.protocol, "A2A");
        assert_eq!(
            A2A_META.spec_version,
            "1.0.0 (2026-03-12, 含 1.0.1 MIME 修正)"
        );
        assert_eq!(A2aPlugin.soft_deps(), &["h2"]);
        assert_eq!(A2A_META.kind, PluginKind::Application);
    }
}
