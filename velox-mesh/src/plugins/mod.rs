//! 协议插件化核心：插件抽象、编译期注册工厂、运行时状态机注册表
//! （KD-1 编译期注册 + KD-8 状态机；02-architecture §4.2/§4.4.3/§4.7/§4.9/§4.10）。
//!
//! 插件分两层（KD-2）：传输插件（h1/h2/h3，出站转发通道 + h2 入站协商开关）与
//! 应用协议插件（a2a/mcp，形态守卫 + 管理面能力标注，透明代理零语义增值）。
//! h1 = 第一个内置插件（KD-3）：默认配置仅启用 h1，数据面转发一律经
//! [`PluginRegistry::resolve_outbound`]（无 h1 硬编码旁路，AC-1 双重成立）。

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, Method};
use serde::Serialize;
use thiserror::Error;
use tokio::sync::{watch, Notify};

use crate::config::PluginsConfig;
use crate::proxy::ProxyError;
use crate::stream::{InflightCell, InflightGuard};

pub mod a2a;
pub mod h1;
pub mod h2;
pub mod h3;
pub mod mcp;

/// 内置插件名（管理面清单顺序 = [`builtin_factories`] 顺序，§4.7.2）。
pub const PLUGIN_H1: &str = "h1";
pub const PLUGIN_H2: &str = "h2";
pub const PLUGIN_H3: &str = "h3";
pub const PLUGIN_A2A: &str = "a2a";
pub const PLUGIN_MCP: &str = "mcp";

/// 形态 ID（§4.4.3 守卫全集；mcp-legacy-passthrough 不守卫、永不拦截，KD-7）。
pub const FORM_GRPC: &str = "grpc";
pub const FORM_A2A_CARD: &str = "a2a-card";

/// a2a 卡片发现路径（A2A 1.0 规范固定，形态匹配精确命中）。
pub const A2A_CARD_PATH: &str = "/.well-known/agent-card.json";

/// 插件分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginKind {
    Transport,
    Application,
}

impl PluginKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PluginKind::Transport => "transport",
            PluginKind::Application => "application",
        }
    }
}

/// 运行态（管理面呈现字符串 = as_str，§4.9.1 状态机）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginRunState {
    Disabled,
    Enabled,
    Draining,
    Failed,
}

impl PluginRunState {
    pub fn as_str(self) -> &'static str {
        match self {
            PluginRunState::Disabled => "disabled",
            PluginRunState::Enabled => "enabled",
            PluginRunState::Draining => "draining",
            PluginRunState::Failed => "failed",
        }
    }
}

/// 插件元数据（编译期常量；spec_version 为版本声明校验与 AC-12 呈现的事实源）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginMeta {
    pub name: &'static str,
    /// 展示名："HTTP/1.1" / "HTTP/2" / "HTTP/3" / "A2A" / "MCP"
    pub protocol: &'static str,
    /// 规范版本串（[plugins.versions] 声明-校验精确比对对象，§4.8.3）
    pub spec_version: &'static str,
    pub kind: PluginKind,
}

/// 请求上下文（形态匹配只允许看这三样，禁读 body——透明代理纪律，§4.2.2）。
pub struct RequestCtx<'a> {
    pub method: &'a Method,
    pub headers: &'a HeaderMap,
    /// `/proxy/{service}` 之后的 rest（`normalized_forward_path` 口径）
    pub path: &'a str,
}

/// 协议插件 trait：仅同步方法（dyn 安全，无 async-trait 依赖，§4.2.2）。
pub trait ProtocolPlugin: Send + Sync {
    fn meta(&self) -> &'static PluginMeta;
    /// 软依赖插件名（Q5）：`["h2"]` for a2a；其余为 `[]`
    fn soft_deps(&self) -> &'static [&'static str] {
        &[]
    }
    /// 请求形态匹配（静态、无 IO、不读 body）：命中返回形态 ID
    fn classify(&self, _ctx: &RequestCtx<'_>) -> Option<&'static str> {
        None
    }
    /// 启用期初始化（h3：构建 quinn Endpoint；其余 `Ok(())`）；
    /// 失败 → 插件置 failed + `plugin_start_failed`（§4.9.1）
    fn start(&self) -> Result<(), String> {
        Ok(())
    }
    /// 卸载期清理（h3：关闭 Endpoint）；默认空
    fn stop(&self) {}
    /// downcast 缝：传输资源（h2 client / h3 endpoint）寄存插件实例内，
    /// 转发路径经 `as_any` 具体化取用（避免 trait 携带 async 方法破坏 dyn 安全）。
    fn as_any(&self) -> &dyn Any;
}

/// 编译期注册的插件工厂（KD-1）：工厂清单随二进制编译，运行时经注册表状态机启停。
/// `build` 接收配置引用（h3 握手超时/信任锚等 per-plugin 参数，§4.8.1）。
pub struct PluginFactory {
    pub meta: PluginMeta,
    pub soft_deps: &'static [&'static str],
    pub build: fn(&PluginsConfig) -> Result<Arc<dyn ProtocolPlugin>, String>,
}

/// 内置清单（顺序即管理面缺省展示顺序，§4.2.3）。
pub fn builtin_factories() -> Vec<PluginFactory> {
    vec![
        h1::factory(),
        h2::factory(),
        h3::factory(),
        a2a::factory(),
        mcp::factory(),
    ]
}

/// (name, spec_version) 清单：`[plugins.versions]` 声明-校验的事实源
/// （config.rs 校验引用；AC-11 版本半边）。
pub fn builtin_spec_versions() -> Vec<(&'static str, &'static str)> {
    builtin_factories()
        .into_iter()
        .map(|f| (f.meta.name, f.meta.spec_version))
        .collect()
}

/// 注册表配置错误（`PluginRegistry::new` fail-fast；开发规范 4 带信息）。
#[derive(Debug, Error)]
pub enum PluginConfigError {
    #[error("未知插件名 '{name}'（已知：{known}）")]
    UnknownPlugin { name: String, known: String },
    #[error("重复插件声明 '{0}'")]
    DuplicatePlugin(String),
    #[error("插件 '{plugin}' 版本声明失配：期望 '{declared}'，实际（编译期）'{actual}'")]
    VersionMismatch {
        plugin: String,
        declared: String,
        actual: String,
    },
}

/// 管理面启停错误（§4.7.1 错误契约：404/409/500）。
#[derive(Debug, Error)]
pub enum AdminError {
    #[error("未知插件 '{0}'")]
    NotFound(String),
    #[error("插件 '{0}' drain 进行中，等待完成后再启用")]
    Draining(String),
    #[error("插件 '{0}' 启用失败：{1}")]
    StartFailed(String, String),
}

/// 插件 cell（§4.2.4）：状态机 + 在途计数 + drain deadline + 强制中断信号。
struct PluginCell {
    state: PluginRunState,
    /// Enabled/Draining/Failed(start 未通过) 时在位
    instance: Option<Arc<dyn ProtocolPlugin>>,
    /// Failed 时在位
    failure_reason: Option<String>,
    /// Draining 时在位
    drain_deadline: Option<Instant>,
    /// 在途流/请求计数（经 [`InflightGuard`] 增减）
    inflight: Arc<InflightCell>,
    /// drain 到期强制中断信号（body 包装持 Receiver，§4.9.3）
    cancel: watch::Sender<bool>,
}

impl PluginCell {
    fn new() -> Self {
        let (cancel, _) = watch::channel(false);
        Self {
            state: PluginRunState::Disabled,
            instance: None,
            failure_reason: None,
            drain_deadline: None,
            inflight: Arc::new(InflightCell::new()),
            cancel,
        }
    }
}

/// 出站传输名（候选链元素，§4.3.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    H1,
    H2,
    H3,
}

impl Transport {
    pub fn as_str(self) -> &'static str {
        match self {
            Transport::H1 => PLUGIN_H1,
            Transport::H2 => PLUGIN_H2,
            Transport::H3 => PLUGIN_H3,
        }
    }

    pub fn is_h3(self) -> bool {
        matches!(self, Transport::H3)
    }
}

impl fmt::Display for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 出站转发计划：候选链（按启用状态过滤；h3 链首，§4.3.4）。
#[derive(Debug, Clone)]
pub struct OutboundPlan {
    chain: Vec<Transport>,
}

impl OutboundPlan {
    /// 链是否恰为 `[h1]`（探测拦截唯一条件，D-5/§4.5.5）。
    pub fn is_h1_only(&self) -> bool {
        self.chain == [Transport::H1]
    }

    pub fn chain(&self) -> &[Transport] {
        &self.chain
    }
}

/// 管理面状态视图（AC-1/AC-12 字段终稿，全 snake_case，§4.2.5）。
#[derive(Debug, Clone, Serialize)]
pub struct PluginStatusView {
    pub name: String,
    pub protocol: String,
    pub spec_version: String,
    pub kind: String,
    pub state: String,
    pub inbound: String,
    pub outbound: String,
    pub degradations: Vec<String>,
    pub failure_reason: Option<String>,
    pub drain_remaining_secs: Option<u64>,
}

/// 方向值域（AC-4 判定源，§4.2.5 表）：
/// - h1：inbound 恒 `enabled`（入站 h1 终结属核心监听层，文档化口径）
/// - h3：inbound 恒 `not_delivered`（v1 未交付，如实标注）
/// - 其余：随插件状态 enabled/disabled
fn direction_of(name: &str, state: PluginRunState) -> (&'static str, &'static str) {
    let active = state == PluginRunState::Enabled;
    let dynamic = if active { "enabled" } else { "disabled" };
    match name {
        PLUGIN_H1 => ("enabled", dynamic),
        PLUGIN_H3 => ("not_delivered", dynamic),
        _ => (dynamic, dynamic),
    }
}

/// 降级标注规则（§4.2.5）：
/// - h2 恒附 `tls_alpn_h2:not_delivered`（Q1 如实标注）
/// - h3 恒附 `inbound:not_delivered`
/// - mcp 恒附 `legacy_versions:passthrough_best_effort`（Q4）
/// - a2a 在 h2 非 Enabled 时附 `grpc_binding_unavailable:h2_disabled`（Q5/AC-5）
fn degradations_of(name: &str, h2_enabled: bool) -> Vec<String> {
    let mut tags = Vec::new();
    match name {
        PLUGIN_H2 => tags.push("tls_alpn_h2:not_delivered".to_string()),
        PLUGIN_H3 => tags.push("inbound:not_delivered".to_string()),
        PLUGIN_MCP => tags.push("legacy_versions:passthrough_best_effort".to_string()),
        PLUGIN_A2A if !h2_enabled => tags.push("grpc_binding_unavailable:h2_disabled".to_string()),
        _ => {}
    }
    tags
}

/// 插件注册表（KD-1/KD-8）：编译期工厂清单 + 运行时状态机。
///
/// 并发模型（§4.2.4）：`std::sync::RwLock` 短临界区（无 await 持锁，沿 discovery.rs
/// 惯例）；实例构建/启停在锁外完成；drain 任务独立 `tokio::spawn`。
/// `disable`/drain 任务需要 `Arc<PluginRegistry>`（任务内回写状态），
/// 故该入口以 `self: &Arc<Self>` 接收（&self 签名的机械精化）。
pub struct PluginRegistry {
    factories: BTreeMap<&'static str, PluginFactory>,
    cells: RwLock<BTreeMap<String, PluginCell>>,
    /// 构建期配置快照（后续手动 enable 时 factory.build 复用同一参数，§4.7.1）
    cfg: PluginsConfig,
    /// drain 窗口默认值（D-1：30s）
    drain_default: Duration,
    /// 优雅退出通道（main 装配期 attach；drain 任务同通道收敛，§4.9.2）
    shutdown: RwLock<Option<watch::Receiver<bool>>>,
}

impl fmt::Debug for PluginRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 实例与 cell 不展开（dyn trait 非 Debug）；状态摘要足够诊断用
        let cells = self.cells.read().unwrap_or_else(|e| e.into_inner());
        let states: Vec<(String, String)> = cells
            .iter()
            .map(|(n, c)| (n.clone(), c.state.as_str().to_string()))
            .collect();
        f.debug_struct("PluginRegistry")
            .field("factories", &self.factories.keys().collect::<Vec<_>>())
            .field("states", &states)
            .field("drain_default", &self.drain_default)
            .finish()
    }
}

impl PluginRegistry {
    /// 按配置声明构建注册表：全工厂入册（Disabled），`enabled` 集合即刻启用
    /// （构建 + start，失败 → Failed 带原因，进程仍启动，§4.9.1）。
    /// 配置校验 fail-fast：未知名/重复名/版本声明失配（§4.8.3）。
    pub fn new(
        cfg: &PluginsConfig,
        factories: Vec<PluginFactory>,
    ) -> Result<Self, PluginConfigError> {
        let known: BTreeSet<&str> = factories.iter().map(|f| f.meta.name).collect();
        let known_list: Vec<&str> = known.iter().copied().collect();

        // ① 未知名 / ② 重复名（enabled 集合）
        let mut seen = BTreeSet::new();
        for name in &cfg.enabled {
            if !known.contains(name.as_str()) {
                return Err(PluginConfigError::UnknownPlugin {
                    name: name.clone(),
                    known: known_list.join(", "),
                });
            }
            if !seen.insert(name.as_str()) {
                return Err(PluginConfigError::DuplicatePlugin(name.clone()));
            }
        }

        // ⑤ 版本声明（AC-11 版本半边）：键已知 + 与编译期 spec_version 精确一致；
        //    校验与启用集合解耦（未启用插件同样校验，§4.8.3.1）
        for (name, declared) in &cfg.versions {
            let Some(factory) = factories.iter().find(|f| f.meta.name == name.as_str()) else {
                return Err(PluginConfigError::UnknownPlugin {
                    name: name.clone(),
                    known: known_list.join(", "),
                });
            };
            if declared != factory.meta.spec_version {
                return Err(PluginConfigError::VersionMismatch {
                    plugin: name.clone(),
                    declared: declared.clone(),
                    actual: factory.meta.spec_version.to_string(),
                });
            }
        }

        let mut cells = BTreeMap::new();
        for factory in &factories {
            cells.insert(factory.meta.name.to_string(), PluginCell::new());
        }
        let registry = Self {
            factories: factories.into_iter().map(|f| (f.meta.name, f)).collect(),
            cells: RwLock::new(cells),
            cfg: cfg.clone(),
            drain_default: Duration::from_secs(cfg.drain_timeout_secs),
            shutdown: RwLock::new(None),
        };

        // 软依赖前向声明（Q5）：a2a 启用而 h2 未启用 → 允许启动 + warn + 降级标注
        let enabled: BTreeSet<&str> = cfg.enabled.iter().map(String::as_str).collect();
        for name in &enabled {
            if let Some(factory) = registry.factories.get(name) {
                for dep in factory.soft_deps {
                    if !enabled.contains(dep) {
                        tracing::warn!(
                            plugin = name,
                            soft_dep = dep,
                            "插件软依赖未启用：管理面将标注降级（Q5）"
                        );
                    }
                }
            }
        }
        for name in &cfg.enabled {
            if let Err(reason) = registry.activate(name) {
                tracing::warn!(plugin = name, %reason, "插件初始启用失败，置为 failed");
            }
        }
        Ok(registry)
    }

    /// 装配期注入优雅退出通道（drain 任务同通道收敛，§4.9.2）。
    pub fn attach_shutdown(&self, rx: watch::Receiver<bool>) {
        *self.shutdown.write().unwrap_or_else(|e| e.into_inner()) = Some(rx);
    }

    fn shutdown_receiver(&self) -> Option<watch::Receiver<bool>> {
        self.shutdown
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 锁外构建实例 + start（§4.9.1 enable 语义）：成功置 Enabled，失败置 Failed。
    /// panic 经 catch_unwind 隔离（§4.10.1）。
    fn activate(&self, name: &str) -> Result<(), String> {
        let factory = self
            .factories
            .get(name)
            .ok_or_else(|| format!("未知插件 '{name}'"))?;
        let cfg = self.cfg.clone();
        let built = catch_unwind(AssertUnwindSafe(|| (factory.build)(&cfg)));
        let instance = match built {
            Ok(Ok(instance)) => instance,
            Ok(Err(reason)) => {
                let msg = format!("构建失败：{reason}");
                self.set_failed(name, msg.clone());
                return Err(msg);
            }
            Err(panic) => {
                let msg = format!("构建 panic：{}", panic_message(&panic));
                self.set_failed(name, msg.clone());
                return Err(msg);
            }
        };
        let started = catch_unwind(AssertUnwindSafe(|| instance.start()));
        match started {
            Ok(Ok(())) => {
                let mut cells = self.cells.write().unwrap_or_else(|e| e.into_inner());
                if let Some(cell) = cells.get_mut(name) {
                    cell.instance = Some(instance);
                    cell.state = PluginRunState::Enabled;
                    cell.failure_reason = None;
                    cell.drain_deadline = None;
                }
                tracing::info!(plugin = name, "plugin_enabled");
                Ok(())
            }
            Ok(Err(reason)) => {
                let msg = format!("start 失败：{reason}");
                self.set_failed(name, msg.clone());
                Err(msg)
            }
            Err(panic) => {
                let msg = format!("start panic：{}", panic_message(&panic));
                self.set_failed(name, msg.clone());
                Err(msg)
            }
        }
    }

    /// 置 Failed（§4.9.1）：保留实例（供手动 enable 重试前 stop()）。
    fn set_failed(&self, name: &str, reason: String) {
        let mut cells = self.cells.write().unwrap_or_else(|e| e.into_inner());
        if let Some(cell) = cells.get_mut(name) {
            cell.state = PluginRunState::Failed;
            cell.failure_reason = Some(reason);
        }
    }

    /// 运行期 panic 边界（§4.10.3）：仅 Enabled → Failed；核心转发与其他协议不受影响。
    pub fn mark_failed(&self, name: &str, reason: String) {
        {
            let mut cells = self.cells.write().unwrap_or_else(|e| e.into_inner());
            let Some(cell) = cells.get_mut(name) else {
                return;
            };
            if cell.state != PluginRunState::Enabled {
                return; // 非 Enabled 态不迁移（disable/drain 流程自有收敛）
            }
            cell.state = PluginRunState::Failed;
            cell.failure_reason = Some(reason.clone());
        }
        tracing::error!(plugin = name, %reason, "plugin_failed");
    }

    /// 管理面启用（§4.7.1）：Disabled/Failed → 构建实例 + start；Enabled → 幂等 no-op；
    /// Draining → 409（唯一非幂等入口，§4.7.1）。
    pub fn enable(&self, name: &str) -> Result<PluginRunState, AdminError> {
        {
            let cells = self.cells.read().unwrap_or_else(|e| e.into_inner());
            let Some(cell) = cells.get(name) else {
                return Err(AdminError::NotFound(name.to_string()));
            };
            match cell.state {
                PluginRunState::Enabled => return Ok(PluginRunState::Enabled),
                PluginRunState::Draining => return Err(AdminError::Draining(name.to_string())),
                PluginRunState::Disabled | PluginRunState::Failed => {}
            }
        }
        // 锁外构建 + start（sync，无 await 持锁）
        match self.activate(name) {
            Ok(()) => Ok(PluginRunState::Enabled),
            Err(reason) => Err(AdminError::StartFailed(name.to_string(), reason)),
        }
    }

    /// 管理面停用（§4.7.1/§4.9.1）：Enabled → Draining（spawn drain 任务）；
    /// Draining → 保持原 deadline（幂等）；Failed/Disabled → 卸载实例置 Disabled。
    pub fn disable(
        self: &Arc<Self>,
        name: &str,
        drain: Duration,
    ) -> Result<PluginRunState, AdminError> {
        let deadline = {
            let mut cells = self.cells.write().unwrap_or_else(|e| e.into_inner());
            let Some(cell) = cells.get_mut(name) else {
                return Err(AdminError::NotFound(name.to_string()));
            };
            match cell.state {
                PluginRunState::Enabled => {
                    cell.state = PluginRunState::Draining;
                    cell.drain_deadline = Some(Instant::now() + drain);
                    tracing::info!(
                        plugin = name,
                        drain_secs = drain.as_secs(),
                        "plugin_draining_started"
                    );
                    cell.drain_deadline.expect("刚置入")
                }
                PluginRunState::Draining => return Ok(PluginRunState::Draining),
                PluginRunState::Failed | PluginRunState::Disabled => {
                    // Failed → Disabled：卸载失败实例（stop 容错）；Disabled → 幂等 no-op
                    if let Some(instance) = cell.instance.take() {
                        let _ = catch_unwind(AssertUnwindSafe(|| instance.stop()));
                    }
                    cell.state = PluginRunState::Disabled;
                    cell.failure_reason = None;
                    cell.drain_deadline = None;
                    return Ok(PluginRunState::Disabled);
                }
            }
        };
        Arc::clone(self).spawn_drain(name.to_string(), deadline);
        Ok(PluginRunState::Draining)
    }

    /// drain 任务（§4.9.2/§4.9.3）：在途=0 立即卸载；到期 cancel 强制中断余流后卸载
    /// （窗口是硬上界）；shutdown 信号同通道收敛；100ms 兜底轮询。
    fn spawn_drain(self: Arc<Self>, name: String, deadline: Instant) {
        tokio::spawn(async move {
            let mut shutdown = self.shutdown_receiver();
            let deadline_tokio = tokio::time::Instant::from_std(deadline);
            loop {
                if self.inflight_count(&name) == 0 {
                    self.finish_drain(&name);
                    tracing::info!(plugin = %name, "plugin_drained");
                    return;
                }
                if Instant::now() >= deadline {
                    // 窗口到期强制中断：cancel watch 置位 → body 包装返回错误、连接终止
                    if let Some(tx) = self.cancel_of(&name) {
                        let _ = tx.send(true);
                    }
                    tracing::warn!(plugin = %name, "plugin_drain_forced");
                    self.finish_drain(&name);
                    return;
                }
                let notify = self.notify_of(&name);
                let wait_notify = async {
                    match notify {
                        Some(n) => n.notified().await,
                        None => {
                            // cell 消失（理论不可达）：兜底轮询
                            tokio::time::sleep(Duration::from_millis(100)).await
                        }
                    }
                };
                let wait_shutdown = async {
                    match shutdown.as_mut() {
                        Some(rx) => {
                            let _ = rx.changed().await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                };
                tokio::select! {
                    _ = wait_notify => {}
                    _ = tokio::time::sleep_until(deadline_tokio) => {}
                    _ = wait_shutdown => {
                        tracing::info!(plugin = %name, "drain 任务随进程关停收敛");
                        self.finish_drain(&name);
                        return;
                    }
                }
            }
        });
    }

    /// drain 完成卸载：Draining → Disabled（instance stop + 移除，§4.9.1）。
    fn finish_drain(&self, name: &str) {
        let mut cells = self.cells.write().unwrap_or_else(|e| e.into_inner());
        if let Some(cell) = cells.get_mut(name) {
            if cell.state == PluginRunState::Draining {
                if let Some(instance) = cell.instance.take() {
                    let _ = catch_unwind(AssertUnwindSafe(|| instance.stop()));
                }
                cell.state = PluginRunState::Disabled;
                cell.drain_deadline = None;
            }
        }
    }

    fn inflight_count(&self, name: &str) -> usize {
        let cells = self.cells.read().unwrap_or_else(|e| e.into_inner());
        cells.get(name).map(|c| c.inflight.count()).unwrap_or(0)
    }

    /// cell 的 notify 句柄（Arc：跨 await 持有，不跨锁临界区）。
    fn notify_of(&self, name: &str) -> Option<Arc<Notify>> {
        let cells = self.cells.read().unwrap_or_else(|e| e.into_inner());
        cells.get(name).map(|c| c.inflight.notify_handle())
    }

    fn cancel_of(&self, name: &str) -> Option<watch::Sender<bool>> {
        let cells = self.cells.read().unwrap_or_else(|e| e.into_inner());
        cells.get(name).map(|c| c.cancel.clone())
    }

    /// body 包装用 cancel receiver（transport guard 通道，§4.9.3）。
    pub fn cancel_receiver(&self, name: &str) -> Option<watch::Receiver<bool>> {
        self.cancel_of(name).map(|tx| tx.subscribe())
    }

    /// 当前启用/排空中插件实例（转发路径取传输资源用，h2 client / h3 endpoint）。
    pub fn instance_of(&self, name: &str) -> Option<Arc<dyn ProtocolPlugin>> {
        let cells = self.cells.read().unwrap_or_else(|e| e.into_inner());
        let cell = cells.get(name)?;
        matches!(
            cell.state,
            PluginRunState::Enabled | PluginRunState::Draining
        )
        .then(|| cell.instance.clone())
        .flatten()
    }

    /// 在途计数句柄（response body 附着，drain 判定依据）。
    pub fn acquire_inflight(&self, name: &str) -> Option<InflightGuard> {
        let cells = self.cells.read().unwrap_or_else(|e| e.into_inner());
        cells.get(name).map(|c| InflightGuard::acquire(&c.inflight))
    }

    pub fn state_of(&self, name: &str) -> Option<PluginRunState> {
        let cells = self.cells.read().unwrap_or_else(|e| e.into_inner());
        cells.get(name).map(|c| c.state)
    }

    pub fn drain_timeout(&self) -> Duration {
        self.drain_default
    }

    /// h2 入站协商开关（serve.rs 逐连接协商用，§4.6）。
    pub fn h2_inbound_allowed(&self) -> bool {
        self.state_of(PLUGIN_H2) == Some(PluginRunState::Enabled)
    }

    /// 管理面清单（BTreeMap 序，稳定输出，§4.2.4）。
    /// meta 一律取工厂常量（cell 与工厂同源构建；spec_version 为编译期锚，AC-12）。
    pub fn snapshot(&self) -> Vec<PluginStatusView> {
        let cells = self.cells.read().unwrap_or_else(|e| e.into_inner());
        let h2_enabled = cells
            .get(PLUGIN_H2)
            .is_some_and(|c| c.state == PluginRunState::Enabled);
        cells
            .iter()
            .map(|(name, cell)| {
                let meta = self
                    .factories
                    .get(name.as_str())
                    .map(|f| f.meta)
                    .expect("cell 与工厂同源构建，工厂必在");
                let state = cell.state;
                let (inbound, outbound) = direction_of(name, state);
                PluginStatusView {
                    name: name.clone(),
                    protocol: meta.protocol.to_string(),
                    spec_version: meta.spec_version.to_string(),
                    kind: meta.kind.as_str().to_string(),
                    state: state.as_str().to_string(),
                    inbound: inbound.to_string(),
                    outbound: outbound.to_string(),
                    degradations: degradations_of(name, h2_enabled),
                    failure_reason: cell.failure_reason.clone(),
                    drain_remaining_secs: cell
                        .drain_deadline
                        .map(|d| d.saturating_duration_since(Instant::now()).as_secs().max(1)),
                }
            })
            .collect()
    }

    /// 形态守卫（§4.4.3/KD-7）+ 命中插件收集（guard 附着用）。
    ///
    /// 遍历**全部注册插件**（含未启用者）调用 `classify`（静态无 IO）——
    /// 未启用插件无实例，用工厂暴力的临时分类实例（build 只构造对象，不 start，零资源）：
    /// 否则「未启用插件的形态请求得 protocol_disabled」（§4.4.3/AC-10）无法成立。
    /// panic 经 catch_unwind 隔离：插件置 Failed + 本请求 `plugin_failed`（AC-10，§4.10.3）。
    pub fn check_forms_and_collect(&self, ctx: &RequestCtx<'_>) -> Result<Vec<String>, ProxyError> {
        let entries: Vec<(String, Arc<dyn ProtocolPlugin>, PluginRunState)> = {
            let cells = self.cells.read().unwrap_or_else(|e| e.into_inner());
            cells
                .iter()
                .filter_map(|(name, cell)| {
                    let state = cell.state;
                    // Enabled/Draining/Failed 用实例；Disabled 用工厂临时分类实例（未 start）
                    let plugin = cell.instance.clone().or_else(|| {
                        self.factories.get(name.as_str()).and_then(|f| {
                            catch_unwind(AssertUnwindSafe(|| (f.build)(&self.cfg)))
                                .ok()
                                .and_then(|r| r.ok())
                        })
                    });
                    plugin.map(|i| (name.clone(), i, state))
                })
                .collect()
        };
        let mut hits = Vec::new();
        for (name, plugin, state) in entries {
            let classified = catch_unwind(AssertUnwindSafe(|| plugin.classify(ctx)));
            let form = match classified {
                Ok(form) => form,
                Err(panic) => {
                    let reason = format!("classify panic：{}", panic_message(&panic));
                    self.mark_failed(&name, reason.clone());
                    return Err(ProxyError::PluginFailed(reason));
                }
            };
            let Some(form) = form else { continue };
            // Disabled 态无实例：临时分类实例命中形态即拒绝（未启用语义）
            let effective = if state == PluginRunState::Disabled {
                PluginRunState::Draining // 复用拒绝分支（同一 protocol_disabled 语义）
            } else {
                state
            };
            match effective {
                PluginRunState::Enabled => hits.push(name),
                PluginRunState::Failed => {
                    return Err(ProxyError::PluginFailed(format!(
                        "插件 '{name}' 处于 failed 状态（命中形态 {form}）"
                    )));
                }
                PluginRunState::Draining | PluginRunState::Disabled => {
                    return Err(ProxyError::ProtocolDisabled(format!(
                        "形态 '{form}' 所属插件 '{name}' 未启用或排空中"
                    )));
                }
            }
        }
        Ok(hits)
    }

    /// 兼容入口（§4.2.4 签名）：仅守卫判定。
    pub fn check_forms(&self, ctx: &RequestCtx<'_>) -> Result<(), ProxyError> {
        self.check_forms_and_collect(ctx).map(|_| ())
    }

    /// 出站链解析（§4.3.4）：Enabled 传输按 h3→h2→h1 排序；空链 → transport_unavailable。
    /// 分类不改变链序（仅决定超时口径与 negcache 生效面）。
    pub fn resolve_outbound(
        &self,
        _class: crate::proxy::RequestClass,
    ) -> Result<OutboundPlan, ProxyError> {
        let order = [Transport::H3, Transport::H2, Transport::H1];
        let chain: Vec<Transport> = order
            .into_iter()
            .filter(|t| self.state_of(t.as_str()) == Some(PluginRunState::Enabled))
            .collect();
        if chain.is_empty() {
            return Err(ProxyError::TransportUnavailable(
                "无任何已启用出站传输（h3/h2/h1 均未启用）".to_string(),
            ));
        }
        Ok(OutboundPlan { chain })
    }
}

/// panic payload → 可读信息（跨类型 best effort）。
fn panic_message(panic: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = panic.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = panic.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::H3PluginConfig;
    use crate::proxy::is_hop_by_hop;
    use axum::http::HeaderValue;
    use std::time::Duration;

    fn registry_with(enabled: &[&str]) -> Arc<PluginRegistry> {
        let cfg = PluginsConfig {
            enabled: enabled.iter().map(|s| s.to_string()).collect(),
            ..PluginsConfig::default()
        };
        Arc::new(PluginRegistry::new(&cfg, builtin_factories()).expect("合法配置"))
    }

    fn ctx_for<'a>(path: &'a str, headers: &'a HeaderMap) -> RequestCtx<'a> {
        RequestCtx {
            method: &Method::GET,
            headers,
            path,
        }
    }

    fn headers_with(ct: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(ct) = ct {
            h.insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_str(ct).unwrap(),
            );
        }
        h
    }

    // —— 状态机全迁移表（§6.1，含幂等收敛，边界场景 6） ——

    #[test]
    fn default_registry_h1_enabled_only() {
        let reg = registry_with(&["h1"]);
        assert_eq!(reg.state_of(PLUGIN_H1), Some(PluginRunState::Enabled));
        for name in [PLUGIN_H2, PLUGIN_H3, PLUGIN_A2A, PLUGIN_MCP] {
            assert_eq!(reg.state_of(name), Some(PluginRunState::Disabled), "{name}");
        }
    }

    #[test]
    fn enable_is_idempotent() {
        let reg = registry_with(&["h1"]);
        let first = reg.enable(PLUGIN_H2);
        assert!(matches!(first, Ok(PluginRunState::Enabled)));
        // enable ×2：幂等 no-op 仍 Enabled
        let second = reg.enable(PLUGIN_H2);
        assert!(matches!(second, Ok(PluginRunState::Enabled)));
        assert_eq!(reg.state_of(PLUGIN_H2), Some(PluginRunState::Enabled));
    }

    #[test]
    fn enable_unknown_plugin_is_not_found() {
        let reg = registry_with(&["h1"]);
        let err = reg.enable("bogus").unwrap_err();
        assert!(err.to_string().contains("未知插件 'bogus'"), "{err}");
    }

    #[test]
    fn config_errors_fail_fast() {
        let cfg = PluginsConfig {
            enabled: vec!["nope".to_string()],
            ..PluginsConfig::default()
        };
        let err = PluginRegistry::new(&cfg, builtin_factories()).unwrap_err();
        assert!(err.to_string().contains("未知插件名 'nope'"), "{err}");

        let cfg = PluginsConfig {
            enabled: vec!["h1".to_string(), "h1".to_string()],
            ..PluginsConfig::default()
        };
        let err = PluginRegistry::new(&cfg, builtin_factories()).unwrap_err();
        assert!(err.to_string().contains("重复插件声明 'h1'"), "{err}");

        // 版本失配（AC-11 版本半边，声明-校验）
        let cfg = PluginsConfig {
            enabled: vec!["h1".to_string()],
            versions: BTreeMap::from([("h2".to_string(), "RFC 9999".to_string())]),
            ..PluginsConfig::default()
        };
        let err = PluginRegistry::new(&cfg, builtin_factories()).unwrap_err();
        assert!(
            err.to_string()
                .contains("期望 'RFC 9999'，实际（编译期）'RFC 9113'"),
            "{err}"
        );

        // 一致声明通过
        let cfg = PluginsConfig {
            enabled: vec!["h1".to_string()],
            versions: BTreeMap::from([("h2".to_string(), "RFC 9113".to_string())]),
            ..PluginsConfig::default()
        };
        assert!(PluginRegistry::new(&cfg, builtin_factories()).is_ok());
    }

    #[tokio::test]
    async fn disable_then_drain_completes_when_inflight_zero() {
        let reg = registry_with(&["h1", "h2"]);
        assert_eq!(reg.state_of(PLUGIN_H2), Some(PluginRunState::Enabled));
        let state = reg.disable(PLUGIN_H2, Duration::from_secs(30)).unwrap();
        assert_eq!(state, PluginRunState::Draining);
        // 在途 = 0 → 立即（任务调度级延迟）收敛为 Disabled
        for _ in 0..100 {
            if reg.state_of(PLUGIN_H2) == Some(PluginRunState::Disabled) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(reg.state_of(PLUGIN_H2), Some(PluginRunState::Disabled));
    }

    #[tokio::test]
    async fn disable_is_idempotent_and_keeps_deadline() {
        let reg = registry_with(&["h1", "h2"]);
        reg.disable(PLUGIN_H2, Duration::from_secs(60)).unwrap();
        // 等 drain 任务首轮判定（在途 0 会立即收敛——为锁 deadline 语义先注入在途 guard）
        let guard = reg.acquire_inflight(PLUGIN_H2).expect("cell 在位");
        // 重新装配：上一个用例的 drain 可能已把它停掉，重新启用后再测
        let _ = reg.enable(PLUGIN_H2);
        let first = reg.disable(PLUGIN_H2, Duration::from_secs(60)).unwrap();
        assert_eq!(first, PluginRunState::Draining);
        let before = reg
            .snapshot()
            .into_iter()
            .find(|v| v.name == PLUGIN_H2)
            .unwrap()
            .drain_remaining_secs;
        // disable ×2：保持原 deadline（不重置窗口，§4.7.1）
        let second = reg.disable(PLUGIN_H2, Duration::from_secs(60)).unwrap();
        assert_eq!(second, PluginRunState::Draining);
        let after = reg
            .snapshot()
            .into_iter()
            .find(|v| v.name == PLUGIN_H2)
            .unwrap()
            .drain_remaining_secs;
        // 两次快照间 deadline 只减不重置（差值 < 2s）
        let (before, after) = (before.unwrap_or(0), after.unwrap_or(0));
        assert!(
            after <= before,
            "deadline 不得重置：before={before} after={after}"
        );
        assert!(before - after < 2, "before={before} after={after}");
        drop(guard);
    }

    #[tokio::test]
    async fn enable_during_draining_is_rejected_with_409_semantics() {
        let reg = registry_with(&["h1", "h2"]);
        let guard = reg.acquire_inflight(PLUGIN_H2).expect("cell 在位");
        reg.disable(PLUGIN_H2, Duration::from_secs(60)).unwrap();
        let err = reg.enable(PLUGIN_H2).unwrap_err();
        assert!(err.to_string().contains("drain 进行中"), "{err}");
        drop(guard);
    }

    // —— 形态匹配与守卫（§6.1；KD-7） ——

    #[test]
    fn check_forms_rejects_disabled_owner() {
        let reg = registry_with(&["h1"]);
        // grpc 形态（h2 未启用）→ protocol_disabled
        let h = headers_with(Some("application/grpc"));
        let err = reg.check_forms(&ctx_for("/call", &h)).unwrap_err();
        assert!(matches!(err, ProxyError::ProtocolDisabled(_)), "{err:?}");
        // a2a-card 形态（a2a 未启用）→ protocol_disabled（AC-9 可判定实例）
        let empty = headers_with(None);
        let err = reg
            .check_forms(&ctx_for("/.well-known/agent-card.json", &empty))
            .unwrap_err();
        assert!(matches!(err, ProxyError::ProtocolDisabled(_)), "{err:?}");
        // 普通请求无形态 → 通过
        assert!(reg.check_forms(&ctx_for("/api", &empty)).is_ok());
    }

    #[test]
    fn check_forms_allows_enabled_owner() {
        let reg = registry_with(&["h1", "h2", "a2a"]);
        let h = headers_with(Some("application/grpc"));
        assert!(reg.check_forms(&ctx_for("/call", &h)).is_ok());
        let empty = headers_with(None);
        assert!(reg
            .check_forms(&ctx_for("/.well-known/agent-card.json", &empty))
            .is_ok());
    }

    #[test]
    fn check_forms_rejects_failed_owner_with_plugin_failed() {
        let reg = registry_with(&["h1", "h2"]);
        reg.mark_failed(PLUGIN_H2, "注入失败".to_string());
        let h = headers_with(Some("application/grpc"));
        let err = reg.check_forms(&ctx_for("/call", &h)).unwrap_err();
        assert!(matches!(err, ProxyError::PluginFailed(_)), "{err:?}");
    }

    // —— panic 注入（假插件 factory；AC-10 前半，§6.2 lifecycle 的单测基础） ——

    /// classify 按 marker 头 panic 的假插件（注册表级隔离验证）。
    struct PanicPlugin;
    static PANIC_META: PluginMeta = PluginMeta {
        name: "panicform",
        protocol: "Panic",
        spec_version: "test",
        kind: PluginKind::Application,
    };
    impl ProtocolPlugin for PanicPlugin {
        fn meta(&self) -> &'static PluginMeta {
            &PANIC_META
        }
        fn classify(&self, ctx: &RequestCtx<'_>) -> Option<&'static str> {
            if ctx.headers.contains_key("x-panic-marker") {
                panic!("注入的 classify panic");
            }
            Some("panic-form") // 自定义形态 ID：不与内建 a2a/h2 守卫冲突
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[test]
    fn classify_panic_is_isolated_and_marks_failed() {
        let factory = PluginFactory {
            meta: PANIC_META,
            soft_deps: &[],
            build: |_cfg| Ok(Arc::new(PanicPlugin)),
        };
        let cfg = PluginsConfig {
            enabled: vec!["h1".to_string(), "panicform".to_string()],
            ..PluginsConfig::default()
        };
        let reg =
            Arc::new(PluginRegistry::new(&cfg, builtin_factories_with(vec![factory])).unwrap());
        // 非 panic 请求：形态命中 Enabled 插件 → 正常收集
        let empty = HeaderMap::new();
        let hits = reg
            .check_forms_and_collect(&ctx_for("/panic-path", &empty))
            .unwrap();
        assert!(hits.contains(&"panicform".to_string()));
        // panic 请求：隔离 → 插件 Failed + 请求 plugin_failed（进程不退）
        let mut marker = HeaderMap::new();
        marker.insert("x-panic-marker", HeaderValue::from_static("1"));
        let err = reg
            .check_forms_and_collect(&ctx_for("/panic-path", &marker))
            .unwrap_err();
        assert!(matches!(err, ProxyError::PluginFailed(_)), "{err:?}");
        assert_eq!(reg.state_of("panicform"), Some(PluginRunState::Failed));
        // 核心不受影响：h1 状态不变，快照含 failed 原因
        assert_eq!(reg.state_of(PLUGIN_H1), Some(PluginRunState::Enabled));
        let view = reg
            .snapshot()
            .into_iter()
            .find(|v| v.name == "panicform")
            .unwrap();
        assert_eq!(view.state, "failed");
        assert!(view.failure_reason.is_some());
        // 手动恢复（D-3）：disable 卸载 → enable 重建
        let disabled = reg.disable("panicform", Duration::from_secs(1)).unwrap();
        assert_eq!(disabled, PluginRunState::Disabled);
        assert!(matches!(
            reg.enable("panicform"),
            Ok(PluginRunState::Enabled)
        ));
    }

    /// builtin_factories 扩展缝（测试注入自定义 factory 用）。
    fn builtin_factories_with(extra: Vec<PluginFactory>) -> Vec<PluginFactory> {
        let mut all = builtin_factories();
        all.extend(extra);
        all
    }

    // —— 出站链解析矩阵（§4.3.4 全组合） ——

    #[tokio::test]
    async fn resolve_outbound_chain_matrix() {
        // 默认：[h1]
        let reg = registry_with(&["h1"]);
        let plan = reg
            .resolve_outbound(crate::proxy::RequestClass::Normal)
            .unwrap();
        assert_eq!(plan.chain(), &[Transport::H1]);
        assert!(plan.is_h1_only());

        // h3+h2+h1：链序 h3→h2→h1（Q2 出站先行）
        let reg = registry_with(&["h1", "h2", "h3"]);
        let plan = reg
            .resolve_outbound(crate::proxy::RequestClass::Streaming)
            .unwrap();
        assert_eq!(plan.chain(), &[Transport::H3, Transport::H2, Transport::H1]);
        assert!(!plan.is_h1_only());

        // h2+h1
        let reg = registry_with(&["h1", "h2"]);
        let plan = reg
            .resolve_outbound(crate::proxy::RequestClass::Normal)
            .unwrap();
        assert_eq!(plan.chain(), &[Transport::H2, Transport::H1]);

        // h3+h1（无 h2）
        let reg = registry_with(&["h1", "h3"]);
        let plan = reg
            .resolve_outbound(crate::proxy::RequestClass::Normal)
            .unwrap();
        assert_eq!(plan.chain(), &[Transport::H3, Transport::H1]);

        // 分类不改变链序
        let reg = registry_with(&["h1", "h2", "h3"]);
        let a = reg
            .resolve_outbound(crate::proxy::RequestClass::Normal)
            .unwrap();
        let b = reg
            .resolve_outbound(crate::proxy::RequestClass::Streaming)
            .unwrap();
        assert_eq!(a.chain(), b.chain());

        // Draining 传输从链剔除（§4.9.1 传输分型：即刻从出站链剔除，不拒答）
        let reg = registry_with(&["h1", "h2"]);
        let guard = reg.acquire_inflight(PLUGIN_H2).unwrap();
        reg.disable(PLUGIN_H2, Duration::from_secs(60)).unwrap();
        let plan = reg
            .resolve_outbound(crate::proxy::RequestClass::Normal)
            .unwrap();
        assert_eq!(plan.chain(), &[Transport::H1], "Draining 传输不入链");
        drop(guard);

        // 全部未启用 → transport_unavailable
        let reg = registry_with(&[]);
        let err = reg
            .resolve_outbound(crate::proxy::RequestClass::Normal)
            .unwrap_err();
        assert!(
            matches!(err, ProxyError::TransportUnavailable(_)),
            "{err:?}"
        );
    }

    // —— 降级标注生成（§6.1：a2a×h2 缺位、h3/h2 恒标注） ——

    #[test]
    fn status_view_degradations_and_directions() {
        // 默认（h2 未启用）：a2a 有软依赖降级标注；h2/h3/mcp 恒标注
        let reg = registry_with(&["h1"]);
        let views: BTreeMap<String, PluginStatusView> = reg
            .snapshot()
            .into_iter()
            .map(|v| (v.name.clone(), v))
            .collect();
        assert_eq!(views.len(), 5, "五条目同构呈现（AC-1）");

        let h1 = &views[PLUGIN_H1];
        assert_eq!(h1.state, "enabled");
        assert_eq!(h1.inbound, "enabled", "h1 inbound 恒 enabled（N5 口径）");
        assert_eq!(h1.outbound, "enabled");
        assert!(h1.degradations.is_empty(), "h1 无降级标注");

        let h2 = &views[PLUGIN_H2];
        assert_eq!(h2.inbound, "disabled");
        assert_eq!(h2.outbound, "disabled");
        assert!(h2
            .degradations
            .contains(&"tls_alpn_h2:not_delivered".to_string()));

        let h3 = &views[PLUGIN_H3];
        assert_eq!(h3.inbound, "not_delivered", "AC-4：入站未交付如实标注");
        assert!(h3
            .degradations
            .contains(&"inbound:not_delivered".to_string()));

        let a2a = &views[PLUGIN_A2A];
        assert!(
            a2a.degradations
                .contains(&"grpc_binding_unavailable:h2_disabled".to_string()),
            "Q5：h2 缺位 → a2a 降级标注"
        );

        let mcp = &views[PLUGIN_MCP];
        assert!(mcp
            .degradations
            .contains(&"legacy_versions:passthrough_best_effort".to_string()));

        // h2 启用后：a2a 降级标注消失；h2 方向随启用转 enabled
        let reg = registry_with(&["h1", "h2"]);
        let views: BTreeMap<String, PluginStatusView> = reg
            .snapshot()
            .into_iter()
            .map(|v| (v.name.clone(), v))
            .collect();
        assert!(
            !views[PLUGIN_A2A]
                .degradations
                .contains(&"grpc_binding_unavailable:h2_disabled".to_string()),
            "h2 enabled → a2a 无降级"
        );
        assert_eq!(views[PLUGIN_H2].inbound, "enabled");
        assert_eq!(views[PLUGIN_H2].outbound, "enabled");

        // 字段集同构（AC-1/AC-12：全部条目共享同一字段序）
        let keys: Vec<&str> = views.values().map(|_| "").collect();
        let _ = keys;
        let serialized: Vec<String> = views
            .values()
            .map(|v| serde_json::to_string(v).unwrap())
            .collect();
        for s in &serialized {
            for field in [
                "\"name\":",
                "\"protocol\":",
                "\"spec_version\":",
                "\"kind\":",
                "\"state\":",
                "\"inbound\":",
                "\"outbound\":",
                "\"degradations\":",
                "\"failure_reason\":",
                "\"drain_remaining_secs\":",
            ] {
                assert!(s.contains(field), "字段缺失：{field} in {s}");
            }
        }
    }

    #[test]
    fn failed_view_carries_reason_and_directions() {
        let reg = registry_with(&["h1", "h2"]);
        reg.mark_failed(PLUGIN_H2, "boom".to_string());
        let view = reg
            .snapshot()
            .into_iter()
            .find(|v| v.name == PLUGIN_H2)
            .unwrap();
        assert_eq!(view.state, "failed");
        assert_eq!(view.failure_reason.as_deref(), Some("boom"));
        assert_eq!(view.inbound, "disabled");
    }

    #[tokio::test]
    async fn drain_remaining_secs_reported_for_draining() {
        let reg = registry_with(&["h1", "h2"]);
        let guard = reg.acquire_inflight(PLUGIN_H2).unwrap();
        reg.disable(PLUGIN_H2, Duration::from_secs(30)).unwrap();
        let view = reg
            .snapshot()
            .into_iter()
            .find(|v| v.name == PLUGIN_H2)
            .unwrap();
        assert_eq!(view.state, "draining");
        let remaining = view.drain_remaining_secs.expect("draining 必报剩余窗口");
        assert!((1..=30).contains(&remaining), "remaining={remaining}");
        drop(guard);
    }

    // —— 辅助断言：hop-by-hop（既有红线逻辑复用确认） ——

    #[test]
    fn hop_by_hop_list_unchanged() {
        for name in [
            "connection",
            "te",
            "trailer",
            "transfer-encoding",
            "upgrade",
        ] {
            assert!(is_hop_by_hop(
                &HeaderName::from_bytes(name.as_bytes()).unwrap()
            ));
        }
        assert!(!is_hop_by_hop(&HeaderName::from_static("content-type")));
        assert!(!is_hop_by_hop(&HeaderName::from_static(
            "x-velox-trace-probe"
        )));
    }

    use axum::http::HeaderName;

    #[tokio::test]
    async fn h3_factory_uses_configured_handshake() {
        // per-plugin 参数经 build(cfg) 传递（§4.8.1）：handshake_timeout_secs 生效
        let cfg = PluginsConfig {
            enabled: vec!["h1".to_string()],
            h3: H3PluginConfig {
                handshake_timeout_secs: 7,
                tls_ca_pem_path: String::new(),
            },
            ..PluginsConfig::default()
        };
        let reg = PluginRegistry::new(&cfg, builtin_factories()).unwrap();
        reg.enable(PLUGIN_H3)
            .expect("h3 start（UDP bind + webpki roots）应成功");
        let plugin = reg.instance_of(PLUGIN_H3).expect("h3 已启用");
        let h3 = plugin
            .as_any()
            .downcast_ref::<h3::H3Plugin>()
            .expect("h3 实例类型");
        assert_eq!(h3.handshake_timeout(), Duration::from_secs(7));
        assert!(h3.endpoint().is_some(), "start 已构建 quinn endpoint");
        // stop 卸载（Endpoint close 不 panic）
        h3.stop();
    }
}
