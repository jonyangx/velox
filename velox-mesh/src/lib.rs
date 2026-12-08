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
pub mod policy_sync;
pub mod probe;
pub mod protection;
pub mod proxy;
pub mod serve;
pub mod stream;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use uuid::Uuid;
use velox_common::metrics::{DynamicMetrics, MetricsRegistry};

use crate::config::PluginsConfig;
use crate::discovery::{Discovery, WatchState};
use crate::plugins::{builtin_factories, PluginRegistry};
use crate::policy_sync::PolicySyncTracker;
use crate::protection::ProtectionManager;

/// mesh 共享状态（数据面与管理面共用；001 基线三字段原样保留）。
pub struct MeshState {
    pub discovery: Arc<Discovery>,
    /// 数据面转发 client（独立于控制面，超时参数独立）
    pub http: reqwest::Client,
    pub started_at: Instant,
}

/// 插件化运行时（002/005/006/008）：MeshState + 插件注册表 + 保护管理器 + 动态策略同步状态 + 指标注册表 + 流式通道 client + 超时口径。
///
/// 数据面/管理面 Router 均以 `Arc<MeshRuntime>` 为 state；既有入口
/// [`api::inbound_router`]（`Arc<MeshState>`）内部以「默认注册表（仅 h1）+ 默认全关闭保护」包装，
/// 既有测试零改动即走同一转发管线（无 h1 硬编码旁路，AC-1）。
pub struct MeshRuntime {
    pub mesh: Arc<MeshState>,
    pub plugins: Arc<PluginRegistry>,
    /// 流量韧性保护管理器（005：限流 / 熔断 / 异常摘除 / 安全重试 / 按服务 LB 策略）
    pub protection: Arc<ProtectionManager>,
    /// 动态策略 Watch 同步状态跟踪器（008：配置中心热更新与管理面观测）
    pub policy_sync: Arc<PolicySyncTracker>,
    /// Prometheus 可观测性指标注册表（006：管理面 `:8101/metrics` 导出）
    pub metrics: Arc<MetricsRegistry>,
    /// h1 Streaming 通道 client（仅 connect_timeout，无总超时；§4.3.1/D-4）
    pub http_stream: reqwest::Client,
    /// 普通请求总超时（既有 request_timeout_secs；Normal 分类请求层封顶）
    pub request_timeout: Duration,
    /// 流式响应空闲超时（`[proxy] stream_idle_timeout_secs`，默认 60s）
    pub stream_idle_timeout: Duration,
}

impl MeshRuntime {
    /// 装配期构造（向后兼容入口）：默认以全关闭 [`ProtectionManager::disabled_default`] 装配。
    pub fn assemble(
        mesh: Arc<MeshState>,
        plugins_cfg: &PluginsConfig,
        request_timeout: Duration,
        stream_idle_timeout: Duration,
    ) -> anyhow::Result<Arc<Self>> {
        Self::assemble_with_protection(
            mesh,
            plugins_cfg,
            Arc::new(ProtectionManager::disabled_default()),
            request_timeout,
            stream_idle_timeout,
        )
    }

    /// 装配期构造（005 兼容入口）：注册表 + 保护管理器，默认关闭动态策略同步。
    pub fn assemble_with_protection(
        mesh: Arc<MeshState>,
        plugins_cfg: &PluginsConfig,
        protection: Arc<ProtectionManager>,
        request_timeout: Duration,
        stream_idle_timeout: Duration,
    ) -> anyhow::Result<Arc<Self>> {
        Self::assemble_full(
            mesh,
            plugins_cfg,
            protection,
            PolicySyncTracker::disabled(),
            request_timeout,
            stream_idle_timeout,
        )
    }

    /// 装配期构造（008 完整形态）：注册表 + 保护管理器 + 动态策略同步状态跟踪器，
    /// 并经 `Weak<ProtectionManager>` 将快照更新清理钩子挂载至 `mesh.discovery`（离线实例 outlier 状态同步回收，NFR-1）。
    pub fn assemble_full(
        mesh: Arc<MeshState>,
        plugins_cfg: &PluginsConfig,
        protection: Arc<ProtectionManager>,
        policy_sync: Arc<PolicySyncTracker>,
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

        let weak_protection = Arc::downgrade(&protection);
        mesh.discovery.set_snapshot_hook(Arc::new(
            move |active: &HashMap<String, HashSet<Uuid>>| {
                if let Some(p) = weak_protection.upgrade() {
                    p.on_snapshot_updated(active);
                }
            },
        ));

        let metrics = MetricsRegistry::new();
        register_mesh_metrics_collector(
            &metrics,
            Arc::downgrade(&mesh.discovery),
            Arc::downgrade(&protection),
            Arc::downgrade(&policy_sync),
        );

        Ok(Arc::new(Self {
            mesh,
            plugins,
            protection,
            policy_sync,
            metrics,
            http_stream,
            request_timeout,
            stream_idle_timeout,
        }))
    }

    /// 既有入口兼容构造：默认注册表（仅 h1）+ 全关闭保护 + 关闭动态策略同步 + 既有 client 复用 + 默认超时锚。
    /// 供 `api::inbound_router(Arc<MeshState>)` 与既有测试缝使用（零回归形态）。
    pub fn legacy_default(mesh: Arc<MeshState>) -> Arc<Self> {
        let plugins = Arc::new(
            PluginRegistry::new(&PluginsConfig::default(), builtin_factories())
                .expect("默认插件配置（enabled=[\"h1\"]）必然合法"),
        );
        let protection = Arc::new(ProtectionManager::disabled_default());
        let policy_sync = PolicySyncTracker::disabled();
        let metrics = MetricsRegistry::new();
        register_mesh_metrics_collector(
            &metrics,
            Arc::downgrade(&mesh.discovery),
            Arc::downgrade(&protection),
            Arc::downgrade(&policy_sync),
        );
        Self {
            mesh,
            plugins,
            protection,
            policy_sync,
            metrics,
            // Streaming 通道复用既有 client（reqwest::Client 内部 Arc，克隆廉价；
            // 既有测试 client 无总超时，空闲超时由 stream_idle_timeout 兜底）
            http_stream: reqwest::Client::new(),
            request_timeout: Duration::from_secs(30),
            stream_idle_timeout: Duration::from_secs(60),
        }
        .into()
    }
}

/// 注册 mesh 动态抓取回调：仅持有 `Weak` 引用防止循环引用，在 `/metrics` 抓取瞬间
/// 按需读取服务发现 watch 状态、动态策略同步状态与保护层最新态势。
fn register_mesh_metrics_collector(
    metrics: &MetricsRegistry,
    discovery: Weak<Discovery>,
    protection: Weak<ProtectionManager>,
    policy_sync: Weak<PolicySyncTracker>,
) {
    metrics.register_collector(move |m: &mut DynamicMetrics| {
        if let Some(disc) = discovery.upgrade() {
            let state_val = match disc.watch_status().state {
                WatchState::Degraded => 0,
                WatchState::Connected => 1,
                WatchState::Polling => 2,
            };
            m.gauge(
                "velox_mesh_registry_watch_state",
                "Registry discovery watch state (0=degraded, 1=connected, 2=polling)",
                &[],
                state_val,
            );
        }
        if let Some(ps) = policy_sync.upgrade() {
            let st = ps.status();
            m.gauge(
                "velox_mesh_config_sync_state",
                "Config center policy watch sync state (-1=disabled, 0=degraded, 1=connected)",
                &[],
                st.state.metric_value(),
            );
            m.counter(
                "velox_mesh_config_sync_rejections_total",
                "Total invalid remote governance policies rejected by mesh",
                &[],
                st.rejections_total,
            );
        }
        if let Some(prot) = protection.upgrade() {
            for s in prot.snapshot_view().services {
                let svc = s.service.as_str();
                let cb_val = match s.circuit_breaker.state {
                    "closed" | "disabled" => 0,
                    "open" => 1,
                    "half_open" => 2,
                    _ => 0,
                };
                m.gauge(
                    "velox_mesh_circuit_state",
                    "Circuit breaker state per service (0=closed/disabled, 1=open, 2=half_open)",
                    &[("service", svc)],
                    cb_val,
                );
                m.counter(
                    "velox_mesh_rate_limited_total",
                    "Total rate-limited requests per service",
                    &[("service", svc)],
                    s.rate_limit.rejected_total,
                );
                m.counter(
                    "velox_mesh_retries_total",
                    "Total retry attempts per service",
                    &[("service", svc)],
                    s.retry.retries_total,
                );
                m.gauge(
                    "velox_mesh_outlier_ejected_instances",
                    "Currently ejected outlier instances per service",
                    &[("service", svc)],
                    s.ejected_instances.len() as i64,
                );
            }
        }
    });
}

/// Streaming 通道连接超时提示值（3s，与既有 connect_timeout 锚一致；纯装配细节）。
fn plugins_cfg_connect_timeout_hint(request_timeout: Duration) -> u64 {
    request_timeout.min(Duration::from_secs(3)).as_secs().max(1)
}
