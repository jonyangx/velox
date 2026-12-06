//! 可编程 header 注入点（FR-8/AC-8）：所有出站请求统一经过注入点；默认不注入任何头。
//!
//! 语义规格 §7.1；注入上下文含 target（Registry/Config/Mesh）与操作标识。

use reqwest::header::HeaderMap;

/// 出站请求目标分类（覆盖三类调用面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectTarget {
    /// velox-registry（注册/心跳/注销/发现/watch）。
    Registry,
    /// velox-config（配置读取）。
    Config,
    /// velox-mesh 数据面（`/proxy`）。
    Mesh,
}

impl InjectTarget {
    /// 目标名称（日志/诊断用）。
    pub fn as_str(&self) -> &'static str {
        match self {
            InjectTarget::Registry => "registry",
            InjectTarget::Config => "config",
            InjectTarget::Mesh => "mesh",
        }
    }
}

/// 注入上下文：target + 操作标识（如 `register` / `heartbeat` / `get_config`）。
#[derive(Debug, Clone, Copy)]
pub struct InjectContext {
    /// 出站目标。
    pub target: InjectTarget,
    /// 操作标识（静态字符串，避免分配）。
    pub operation: &'static str,
}

/// header 注入器扩展点：默认实现不注入；业务可注入 Trace 上下文 / 鉴权头（本需求不实现具体方案）。
pub trait HeaderInjector: Send + Sync + 'static {
    /// 在出站请求 header 上注入内容（`headers` 已含 SDK 默认头与调用方显式头）。
    fn inject(&self, ctx: &InjectContext, headers: &mut HeaderMap);
}
