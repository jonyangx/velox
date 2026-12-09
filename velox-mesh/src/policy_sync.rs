//! 动态治理策略后台 Watch 同步器（008-mesh-dynamic-policy / ADR 0011）。
//!
//! 职责：
//! - 消费 `velox-config` `GET /api/v1/config/watch?namespace={ns}[&revision={r}]&timeout_secs={t}`；
//! - 先反序列化为 [`DynamicGovernancePolicy`] 并执行 `validate()`，合法后与本地 TOML 基线合并
//!   并原子热切换 [`ProtectionManager`]；
//! - 非法配置隔离：拒绝应用、保留当前生效策略、记录 `WARN` 日志、`last_error` 与拒绝计数；
//! - 远端 `policy_key` 被删除时平滑回退至本地基线；
//! - 控制面不可达/非 200 时切为 `degraded`，指数退避 + `[delay/2, delay]` 抖动重连，
//!   全程响应 `shutdown` 通道优雅退出。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use uuid::Uuid;

use crate::config::{ConfigCenterConfig, DynamicGovernancePolicy};
use crate::protection::ProtectionManager;

/// 配置中心动态策略同步状态（管理面 `/api/v1/mesh/status` 与 `/metrics` 观测用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSyncState {
    Disabled,
    Connected,
    Degraded,
}

impl ConfigSyncState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Connected => "connected",
            Self::Degraded => "degraded",
        }
    }

    /// 映射至 Prometheus Gauge `velox_mesh_config_sync_state`（-1=disabled, 0=degraded, 1=connected）。
    pub fn metric_value(&self) -> i64 {
        match self {
            Self::Disabled => -1,
            Self::Degraded => 0,
            Self::Connected => 1,
        }
    }
}

/// 动态策略同步态势快照。
#[derive(Debug, Clone)]
pub struct ConfigSyncStatus {
    pub state: ConfigSyncState,
    pub revision: Option<u64>,
    pub last_error: Option<String>,
    pub rejections_total: u64,
}

struct PolicySyncInner {
    state: ConfigSyncState,
    revision: Option<u64>,
    last_error: Option<String>,
}

/// 线程安全的动态策略同步状态跟踪器（挂载于 `MeshRuntime`）。
pub struct PolicySyncTracker {
    inner: RwLock<PolicySyncInner>,
    rejections_total: AtomicU64,
}

impl PolicySyncTracker {
    /// 默认关闭形态：`[config_center].enabled = false` 时使用，不发起任何外部请求。
    pub fn disabled() -> Arc<Self> {
        Arc::new(Self {
            inner: RwLock::new(PolicySyncInner {
                state: ConfigSyncState::Disabled,
                revision: None,
                last_error: None,
            }),
            rejections_total: AtomicU64::new(0),
        })
    }

    /// 启用初始形态：初始置 `Degraded`，待首次 watch 成功拉取后转 `Connected`。
    pub fn enabled_initial() -> Arc<Self> {
        Arc::new(Self {
            inner: RwLock::new(PolicySyncInner {
                state: ConfigSyncState::Degraded,
                revision: None,
                last_error: None,
            }),
            rejections_total: AtomicU64::new(0),
        })
    }

    /// 获取当前同步态势快照。
    pub fn status(&self) -> ConfigSyncStatus {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        ConfigSyncStatus {
            state: g.state,
            revision: g.revision,
            last_error: g.last_error.clone(),
            rejections_total: self.rejections_total.load(Ordering::Relaxed),
        }
    }

    /// 记录一次新 revision 的策略成功应用（或回退本地基线）：转 `Connected` 并清空 `last_error`。
    fn record_applied(&self, revision: u64) {
        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        g.state = ConfigSyncState::Connected;
        g.revision = Some(revision);
        g.last_error = None;
    }

    /// 记录一次非法远端策略拒绝：保持 `Connected` 与新 revision（防空转死循环），写入 `last_error` 并递增拒绝计数。
    fn record_rejection(&self, revision: u64, err_msg: String) {
        self.rejections_total.fetch_add(1, Ordering::Relaxed);
        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        g.state = ConfigSyncState::Connected;
        g.revision = Some(revision);
        g.last_error = Some(err_msg);
    }

    /// 记录一次超时空转 200（revision 未变化）：维持/恢复 `Connected`；若由 `Degraded` 恢复则清空传输错误，
    /// 否则保留已有的策略拒绝错误信息。
    fn record_heartbeat(&self) {
        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if g.state == ConfigSyncState::Degraded {
            g.last_error = None;
        }
        g.state = ConfigSyncState::Connected;
    }

    /// 记录一次传输/协议/非 200 错误：切为 `Degraded` 并记录错误原因。
    fn record_error(&self, err_msg: String) {
        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        g.state = ConfigSyncState::Degraded;
        g.last_error = Some(err_msg);
    }
}

/// `velox-config` `GET /api/v1/config/watch?namespace=...` 响应体契约。
#[derive(Debug, Deserialize)]
struct ConfigWatchResponse {
    revision: u64,
    items: BTreeMap<String, serde_json::Value>,
}

/// 发起一次 `/api/v1/config/watch` 长轮询请求并解析 JSON 响应（非 200 视为失败）。
async fn fetch_config_watch(
    http: &reqwest::Client,
    url: &str,
) -> anyhow::Result<ConfigWatchResponse> {
    let resp = http.get(url).send().await?;
    let status = resp.status();
    if status != reqwest::StatusCode::OK {
        anyhow::bail!("config watch returned non-200 status: {status}");
    }
    let body = resp.json::<ConfigWatchResponse>().await?;
    Ok(body)
}

/// 指数退避 + `[delay/2, delay]` 抖动计算（利用 `Uuid::new_v4` 随机字节，零新增依赖）。
fn compute_backoff(base_ms: u64, max_ms: u64, attempt: u32) -> Duration {
    let base = base_ms.max(1);
    let max = max_ms.max(base);
    let factor = 1u64 << attempt.min(16);
    let delay_ms = base.saturating_mul(factor).min(max);
    let half_ms = delay_ms / 2;
    let span_ms = delay_ms.saturating_sub(half_ms);
    if span_ms == 0 {
        return Duration::from_millis(delay_ms);
    }
    let bytes = *Uuid::new_v4().as_bytes();
    let rand_u64 = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let jitter_ms = half_ms + (rand_u64 % span_ms.saturating_add(1));
    Duration::from_millis(jitter_ms)
}

/// 后台动态策略 Watch 长轮询循环（008 FR-2~FR-4）：
/// - 首轮无 `revision` 拉取命名空间当前快照，之后附带 `revision` 挂起长轮询；
/// - 收到新 `revision` 时查找 `items[cfg.policy_key]`：
///   - 不存在：平滑回退本地基线策略；
///   - 存在：反序列化 + `validate()`，合法则合并基线并原子重载，非法则拒绝并留存当前策略；
/// - `revision` 未变（超时空转 200）：保持 `Connected` 不重载；
/// - 传输/非 200/解析错：转 `Degraded` 保留旧策略只读降级，按指数退避 + 抖动重连；
/// - 全程 `tokio::select!` 监听 `shutdown` 立即退出。
pub async fn run_config_watcher(
    cfg: ConfigCenterConfig,
    watch_http: reqwest::Client,
    protection: Arc<ProtectionManager>,
    tracker: Arc<PolicySyncTracker>,
    mut shutdown: watch::Receiver<bool>,
) {
    if *shutdown.borrow() {
        return;
    }

    let base = cfg.endpoint.trim_end_matches('/').to_string();
    let timeout_secs = cfg.watch_timeout_secs.clamp(1, 300);
    let mut last_revision: Option<u64> = None;
    let mut attempt: u32 = 0;

    loop {
        let url = match last_revision {
            None => format!(
                "{base}/api/v1/config/watch?namespace={}&timeout_secs={timeout_secs}",
                cfg.namespace
            ),
            Some(rev) => format!(
                "{base}/api/v1/config/watch?namespace={}&revision={rev}&timeout_secs={timeout_secs}",
                cfg.namespace
            ),
        };

        let result = tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow_and_update() {
                    tracing::info!("config watch 任务收到关停信号，退出");
                    return;
                }
                continue;
            }
            res = fetch_config_watch(&watch_http, &url) => res,
        };

        match result {
            Ok(mut resp) => {
                attempt = 0;
                if last_revision != Some(resp.revision) {
                    let rev = resp.revision;
                    last_revision = Some(rev);

                    match resp.items.remove(&cfg.policy_key) {
                        None => {
                            let was_remote = protection.policy_meta().0 == "config_center";
                            protection.reload_local_baseline();
                            tracker.record_applied(rev);
                            if was_remote {
                                tracing::info!(
                                    revision = rev,
                                    namespace = %cfg.namespace,
                                    key = %cfg.policy_key,
                                    "远端治理策略键已移除，回退至本地基线策略"
                                );
                            } else {
                                tracing::debug!(
                                    revision = rev,
                                    namespace = %cfg.namespace,
                                    key = %cfg.policy_key,
                                    "配置中心尚无远端治理策略键，沿用本地基线策略"
                                );
                            }
                        }
                        Some(raw_val) => {
                            match serde_json::from_value::<DynamicGovernancePolicy>(raw_val)
                                .map_err(|e| format!("反序列化远端治理策略失败：{e}"))
                                .and_then(|policy| policy.validate().map(|()| policy))
                            {
                                Ok(policy) => {
                                    let (base_prot, base_lb) = protection.baseline();
                                    let (base_zone, base_routing) = protection.routing_baseline();
                                    let eff_prot =
                                        policy.protection.unwrap_or_else(|| base_prot.clone());
                                    let (eff_lb, eff_zone) = match policy.load_balancer {
                                        Some(lb) => {
                                            let trimmed_zone = lb.preferred_zone.trim();
                                            let zone = if trimmed_zone.is_empty() {
                                                base_zone.to_string()
                                            } else {
                                                trimmed_zone.to_string()
                                            };
                                            (lb.strategy, zone)
                                        }
                                        None => (base_lb, base_zone.to_string()),
                                    };
                                    let eff_routing =
                                        policy.routing.unwrap_or_else(|| base_routing.clone());
                                    protection.reload_with_routing(
                                        eff_prot,
                                        eff_lb,
                                        eff_zone.clone(),
                                        eff_routing,
                                        rev,
                                    );
                                    tracker.record_applied(rev);
                                    tracing::info!(
                                        revision = rev,
                                        namespace = %cfg.namespace,
                                        key = %cfg.policy_key,
                                        lb_strategy = ?eff_lb,
                                        preferred_zone = %eff_zone,
                                        "已从配置中心热更新治理策略"
                                    );
                                }
                                Err(err_msg) => {
                                    tracker.record_rejection(rev, err_msg.clone());
                                    tracing::warn!(
                                        revision = rev,
                                        namespace = %cfg.namespace,
                                        key = %cfg.policy_key,
                                        error = %err_msg,
                                        "拒绝非法远端治理策略，保留当前生效策略"
                                    );
                                }
                            }
                        }
                    }
                } else {
                    tracker.record_heartbeat();
                }
            }
            Err(e) => {
                let err_msg = e.to_string();
                tracker.record_error(err_msg);
                let sleep_dur =
                    compute_backoff(cfg.watch_backoff_base_ms, cfg.watch_backoff_max_ms, attempt);
                tracing::warn!(
                    error = %e,
                    attempt,
                    backoff_ms = sleep_dur.as_millis() as u64,
                    "config watch 失败，保留当前生效策略只读降级，等待退避重连"
                );
                attempt = attempt.saturating_add(1);

                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow_and_update() {
                            tracing::info!("config watch 退避期间收到关停信号，退出");
                            return;
                        }
                    }
                    _ = tokio::time::sleep(sleep_dur) => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_state_str_and_metric_values() {
        assert_eq!(ConfigSyncState::Disabled.as_str(), "disabled");
        assert_eq!(ConfigSyncState::Disabled.metric_value(), -1);
        assert_eq!(ConfigSyncState::Degraded.as_str(), "degraded");
        assert_eq!(ConfigSyncState::Degraded.metric_value(), 0);
        assert_eq!(ConfigSyncState::Connected.as_str(), "connected");
        assert_eq!(ConfigSyncState::Connected.metric_value(), 1);
    }

    #[test]
    fn tracker_state_transitions_and_rejection_counter() {
        let disabled = PolicySyncTracker::disabled();
        let st = disabled.status();
        assert_eq!(st.state, ConfigSyncState::Disabled);
        assert_eq!(st.revision, None);
        assert_eq!(st.last_error, None);
        assert_eq!(st.rejections_total, 0);

        let tracker = PolicySyncTracker::enabled_initial();
        assert_eq!(tracker.status().state, ConfigSyncState::Degraded);

        tracker.record_applied(1);
        let st = tracker.status();
        assert_eq!(st.state, ConfigSyncState::Connected);
        assert_eq!(st.revision, Some(1));
        assert_eq!(st.last_error, None);

        tracker.record_rejection(2, "invalid threshold".to_string());
        let st = tracker.status();
        assert_eq!(st.state, ConfigSyncState::Connected);
        assert_eq!(st.revision, Some(2));
        assert_eq!(st.last_error.as_deref(), Some("invalid threshold"));
        assert_eq!(st.rejections_total, 1);

        // 空转心跳不覆盖已有的拒绝错误
        tracker.record_heartbeat();
        assert_eq!(
            tracker.status().last_error.as_deref(),
            Some("invalid threshold")
        );

        // 故障降级后再空转恢复，应清空传输错误并回到 Connected
        tracker.record_error("503 unavailable".to_string());
        assert_eq!(tracker.status().state, ConfigSyncState::Degraded);
        tracker.record_heartbeat();
        let st = tracker.status();
        assert_eq!(st.state, ConfigSyncState::Connected);
        assert_eq!(st.last_error, None);
        assert_eq!(st.rejections_total, 1);
    }

    #[test]
    fn backoff_respects_half_to_full_bounds() {
        for attempt in 0..8 {
            let d = compute_backoff(100, 1000, attempt);
            let expected_cap = (100u64 << attempt).min(1000);
            let ms = d.as_millis() as u64;
            assert!(
                ms >= expected_cap / 2 && ms <= expected_cap,
                "attempt={attempt} ms={ms} not in [{}, {expected_cap}]",
                expected_cap / 2
            );
        }
    }
}
