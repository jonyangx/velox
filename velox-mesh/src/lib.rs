//! velox-mesh 库入口。
//!
//! 职责：导出各模块与共享状态，供集成测试（`tests/`）直接 import——bin crate
//! 私有模块无法从 `tests/` 引用（与 velox-registry/src/lib.rs 同一定案，本 feature
//! 首个 mesh 集成套件落位的前置，见 02-architecture §6.2）；进程装配 `run()`
//! 留在 main.rs（main 只装配，禁业务逻辑）。
//!
//! 002 协议插件化（ADR 0006）：插件注册表/流式包装/入站协商随 [`MeshRuntime`]
//! 挂载（`MeshState` 保持三字段原样——`probe.rs`/`proxy_compat.rs` 既有构造与
//! 红线零 diff 约束，见 02 §6.4/§6.6；扩展点落在 Runtime 包装，行为语义与
//! 「MeshState 扩展」等价，DA 汇报已声明该实现层偏差与理由）。

pub mod api;
pub mod config;
pub mod discovery;
pub mod plugins;
pub mod probe;
pub mod proxy;
pub mod serve;
pub mod stream;

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::PluginsConfig;
use crate::discovery::Discovery;
use crate::plugins::{builtin_factories, PluginRegistry};

/// mesh 共享状态（数据面与管理面共用；001 基线三字段原样保留）。
pub struct MeshState {
    pub discovery: Arc<Discovery>,
    /// 数据面转发 client（独立于控制面，超时参数独立）
    pub http: reqwest::Client,
    pub started_at: Instant,
}

/// 插件化运行时（002）：MeshState + 插件注册表 + 流式通道 client + 超时口径。
///
/// 数据面/管理面 Router 均以 `Arc<MeshRuntime>` 为 state；既有入口
/// [`api::inbound_router`]（`Arc<MeshState>`）内部以「默认注册表（仅 h1）」包装，
/// 既有测试零改动即走同一转发管线（无 h1 硬编码旁路，AC-1）。
pub struct MeshRuntime {
    pub mesh: Arc<MeshState>,
    pub plugins: Arc<PluginRegistry>,
    /// h1 Streaming 通道 client（仅 connect_timeout，无总超时；§4.3.1/D-4）
    pub http_stream: reqwest::Client,
    /// 普通请求总超时（既有 request_timeout_secs；h2/h3 Normal 分类请求层封顶）
    pub request_timeout: Duration,
    /// 流式响应空闲超时（`[proxy] stream_idle_timeout_secs`，默认 60s）
    pub stream_idle_timeout: Duration,
}

impl MeshRuntime {
    /// 装配期构造（main.rs）：注册表来自配置声明（fail-fast 校验在 Config::load
    /// 已过，此处构建失败同样 fail-fast）。
    pub fn assemble(
        mesh: Arc<MeshState>,
        plugins_cfg: &PluginsConfig,
        request_timeout: Duration,
        stream_idle_timeout: Duration,
    ) -> anyhow::Result<Arc<Self>> {
        let plugins = Arc::new(
            PluginRegistry::new(plugins_cfg, builtin_factories())
                .map_err(|e| anyhow::anyhow!("插件注册表构建失败：{e}"))?,
        );
        // Streaming 通道：仅连接超时（总超时会截断长 SSE/gRPC 流，D-4）
        let http_stream = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(plugins_cfg_connect_timeout_hint(
                request_timeout,
            )))
            .build()
            .map_err(|e| anyhow::anyhow!("h1 流式 client 构建失败：{e}"))?;
        Ok(Arc::new(Self {
            mesh,
            plugins,
            http_stream,
            request_timeout,
            stream_idle_timeout,
        }))
    }

    /// 既有入口兼容构造：默认注册表（仅 h1）+ 既有 client 复用 + 默认超时锚。
    /// 供 `api::inbound_router(Arc<MeshState>)` 与既有测试缝使用（零回归形态）。
    pub fn legacy_default(mesh: Arc<MeshState>) -> Arc<Self> {
        let plugins = Arc::new(
            PluginRegistry::new(&PluginsConfig::default(), builtin_factories())
                .expect("默认插件配置（enabled=[\"h1\"]）必然合法"),
        );
        Self {
            mesh,
            plugins,
            // Streaming 通道复用既有 client（reqwest::Client 内部 Arc，克隆廉价；
            // 既有测试 client 无总超时，空闲超时由 stream_idle_timeout 兜底）
            http_stream: reqwest::Client::new(),
            request_timeout: Duration::from_secs(30),
            stream_idle_timeout: Duration::from_secs(60),
        }
        .into()
    }
}

/// Streaming 通道连接超时提示值（3s，与既有 connect_timeout 锚一致；纯装配细节）。
fn plugins_cfg_connect_timeout_hint(request_timeout: Duration) -> u64 {
    request_timeout.min(Duration::from_secs(3)).as_secs().max(1)
}
