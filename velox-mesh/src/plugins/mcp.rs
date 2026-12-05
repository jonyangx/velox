//! MCP 应用协议插件（MCP "2.0" = 规范版期 2026-07-28；KD-2/KD-7，
//! 02-architecture §4.4.2）。
//!
//! 透明代理零语义增值：无状态化（无会话亲和）核心本就满足（Discovery::pick 轮询 +
//! 无粘滞状态）；Streamable HTTP + SSE 由核心流式回吐保证；`Mcp-Session-Id` /
//! `MCP-Protocol-Version` 等请求头不在 hop-by-hop 名单 → 原样透传；旧日期版本
//! （2025-03-26/06-18/11-25，带握手与会话头）按 Q4「透传尽力而为」，管理面恒附
//! 降级标注。流量级守卫不设（KD-7 诚实决策）：2026-07-28 无状态化后协议标识随
//! `_meta` 入 body（读 body 违反透明代理纪律）→ mcp 启用/停用只影响管理面能力
//! 标注，不影响流量转发（GATE2 N4：标注型开关，防运维误读为流量级开关）。

use std::sync::Arc;

use crate::plugins::{PluginFactory, PluginKind, PluginMeta, RequestCtx};

pub(crate) static MCP_META: PluginMeta = PluginMeta {
    name: crate::plugins::PLUGIN_MCP,
    protocol: "MCP",
    spec_version: "2026-07-28",
    kind: PluginKind::Application,
};

/// MCP 插件实例（无自有资源：透明代理语义由核心转发管线承载）。
#[derive(Debug, Default)]
pub struct McpPlugin;

pub(crate) fn factory() -> PluginFactory {
    PluginFactory {
        meta: MCP_META,
        soft_deps: &[],
        build: |_cfg| Ok(Arc::new(McpPlugin)),
    }
}

impl super::ProtocolPlugin for McpPlugin {
    fn meta(&self) -> &'static PluginMeta {
        &MCP_META
    }

    /// 恒 None（KD-7）：无确定性流量标记 → 不设流量级守卫；
    /// 旧版会话头（`mcp-session-id`）是唯一确定性标记，但按 Q4 永不拦截
    /// （透传尽力而为），无需在守卫路径判定。
    fn classify(&self, _ctx: &RequestCtx<'_>) -> Option<&'static str> {
        None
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

    #[test]
    fn never_intercepts_any_form() {
        // KD-7：mcp 流量不设流量级守卫；mcp-session-id 请求同样不拦截（Q4 透传）
        let plugin = McpPlugin;
        let mut headers = HeaderMap::new();
        headers.insert("mcp-session-id", "abc".parse().unwrap());
        headers.insert("content-type", "application/json".parse().unwrap());
        let ctx = RequestCtx {
            method: &Method::POST,
            headers: &headers,
            path: "/mcp",
        };
        assert_eq!(plugin.classify(&ctx), None);
        let empty = HeaderMap::new();
        let ctx2 = RequestCtx {
            method: &Method::GET,
            headers: &empty,
            path: "/.well-known/agent-card.json",
        };
        assert_eq!(plugin.classify(&ctx2), None);
    }

    #[test]
    fn metadata_anchors() {
        assert_eq!(MCP_META.name, "mcp");
        assert_eq!(MCP_META.protocol, "MCP");
        assert_eq!(MCP_META.spec_version, "2026-07-28");
        assert_eq!(MCP_META.kind, PluginKind::Application);
    }
}
