//! 流量韧性保护子模块（005-mesh-resilience-watch / ADR 0008）。
//!
//! 聚合四项单机进程内数据面保护能力：
//! - 服务级限流（[`rate_limit::ServiceRateLimiter`]）
//! - 服务级三态熔断（[`circuit_breaker::CircuitBreaker`]）
//! - 实例级异常摘除（[`outlier::OutlierDetector`]）
//! - 安全重试与重试预算（[`retry::RetryPolicy`]）
//!
//! 全部时间判定经 [`Clock`] 抽象，生产用 [`SystemClock`]，测试用 [`MockClock`]，
//! 彻底消除依赖 `sleep` 导致的测试抖动（ADR 0008 D8）。

pub mod circuit_breaker;
pub mod outlier;
pub mod rate_limit;
pub mod retry;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use uuid::Uuid;

use crate::config::{LoadBalancerStrategy, ProtectionConfig, RoutingConfig, ServiceRoutingConfig};
use crate::discovery::Endpoint;

pub use circuit_breaker::{
    CbOutcome, CbPermit, CircuitBreaker, CircuitBreakerView, CircuitOpenInfo,
};
pub use outlier::{EjectedInstanceView, OutlierDetector};
pub use rate_limit::{RateLimitLease, RateLimitRejected, RateLimitView, ServiceRateLimiter};
pub use retry::{RetryPolicy, RetryView};

/// 单调时钟抽象（D8：生产用 `SystemClock`，测试用 `MockClock`）。
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Instant;
}

/// 生产环境单调时钟。
#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// 可控模拟时钟（供单测与集成测试确定性推进时间）。
#[derive(Debug)]
pub struct MockClock {
    now: Mutex<Instant>,
}

impl MockClock {
    pub fn new() -> Self {
        Self {
            now: Mutex::new(Instant::now()),
        }
    }

    pub fn advance(&self, delta: Duration) {
        let mut g = self.now.lock().unwrap_or_else(|e| e.into_inner());
        *g += delta;
    }
}

impl Default for MockClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for MockClock {
    fn now(&self) -> Instant {
        *self.now.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 单个服务的生效保护管线集合。
pub struct ServiceProtection {
    pub service: String,
    pub lb_strategy: LoadBalancerStrategy,
    pub rate_limiter: Option<ServiceRateLimiter>,
    pub circuit_breaker: Option<Arc<CircuitBreaker>>,
    pub outlier: Option<OutlierDetector>,
    pub retry_policy: Option<RetryPolicy>,
}

impl ServiceProtection {
    pub fn try_acquire_rate_limit(&self) -> Result<RateLimitLease, RateLimitRejected> {
        match &self.rate_limiter {
            Some(limiter) => limiter.try_acquire(),
            None => Ok(RateLimitLease::noop()),
        }
    }

    pub fn before_circuit_request(&self) -> Result<CbPermit, CircuitOpenInfo> {
        match &self.circuit_breaker {
            Some(cb) => cb.before_request(),
            None => Ok(CbPermit::noop()),
        }
    }

    pub fn filter_outliers(&self, endpoints: &[Endpoint]) -> Vec<Endpoint> {
        match &self.outlier {
            Some(o) => o.filter_candidates(endpoints),
            None => endpoints.to_vec(),
        }
    }

    pub fn record_outlier_success(&self, instance_id: Uuid) {
        if let Some(o) = &self.outlier {
            o.record_success(instance_id);
        }
    }

    pub fn record_outlier_failure(&self, instance_id: Uuid) {
        if let Some(o) = &self.outlier {
            o.record_failure(instance_id);
        }
    }

    pub fn max_retries(&self) -> u32 {
        self.retry_policy
            .as_ref()
            .map_or(0, RetryPolicy::max_retries)
    }

    pub fn record_retry_request(&self) {
        if let Some(r) = &self.retry_policy {
            r.record_request();
        }
    }

    pub fn view(&self) -> ServiceProtectionView {
        ServiceProtectionView {
            service: self.service.clone(),
            lb_strategy: self.lb_strategy,
            circuit_breaker: self.circuit_breaker.as_ref().map_or(
                CircuitBreakerView {
                    enabled: false,
                    state: "disabled",
                    window_requests: 0,
                    window_failures: 0,
                    failure_rate: 0.0,
                    open_remaining_secs: 0,
                    rejected_total: 0,
                },
                |cb| cb.view(),
            ),
            rate_limit: self.rate_limiter.as_ref().map_or(
                RateLimitView {
                    enabled: false,
                    qps: 0,
                    burst: 0,
                    max_concurrent: 0,
                    inflight: 0,
                    rejected_total: 0,
                },
                ServiceRateLimiter::view,
            ),
            retry: self.retry_policy.as_ref().map_or(
                RetryView {
                    enabled: false,
                    retries_total: 0,
                    budget_exhausted_total: 0,
                },
                RetryPolicy::view,
            ),
            ejected_instances: self
                .outlier
                .as_ref()
                .map_or_else(Vec::new, OutlierDetector::ejected_views),
        }
    }
}

/// 管理面单服务保护态势快照（snake_case JSON）。
#[derive(Debug, Clone, Serialize)]
pub struct ServiceProtectionView {
    pub service: String,
    pub lb_strategy: LoadBalancerStrategy,
    pub circuit_breaker: CircuitBreakerView,
    pub rate_limit: RateLimitView,
    pub retry: RetryView,
    pub ejected_instances: Vec<EjectedInstanceView>,
}

/// 管理面整体保护态势响应。
#[derive(Debug, Clone, Serialize)]
pub struct ProtectionSnapshotView {
    pub default_lb_strategy: LoadBalancerStrategy,
    pub policy_source: &'static str,
    pub policy_revision: Option<u64>,
    pub services: Vec<ServiceProtectionView>,
}

/// 人工复位结果响应。
#[derive(Debug, Clone, Serialize)]
pub struct ResetResult {
    pub service: String,
    pub existed: bool,
    pub circuit_reset: bool,
    pub cleared_ejected_instances: usize,
}

/// 当前生效的治理策略快照（由 `active` 读写锁保护，支持 `reload` / `reload_local_baseline` 原子切换）。
#[derive(Debug, Clone)]
struct ActivePolicy {
    config: ProtectionConfig,
    lb_default: LoadBalancerStrategy,
    preferred_zone: String,
    routing: RoutingConfig,
    source: &'static str,
    revision: Option<u64>,
}

/// 跨服务保护管理器（挂载于 `MeshRuntime`）。
///
/// 锁序约定：全局严格遵循 `active` -> `services`，禁止持有 `services` 锁时再获取 `active`，
/// 防止 `resolve` 与 `reload` 并发交叉死锁或写入过期策略缓存。
pub struct ProtectionManager {
    baseline_config: ProtectionConfig,
    baseline_lb: LoadBalancerStrategy,
    baseline_preferred_zone: String,
    baseline_routing: RoutingConfig,
    active: RwLock<ActivePolicy>,
    clock: Arc<dyn Clock>,
    services: RwLock<HashMap<String, Arc<ServiceProtection>>>,
}

impl ProtectionManager {
    pub fn new(config: ProtectionConfig, lb_default: LoadBalancerStrategy) -> Self {
        Self::with_clock(config, lb_default, Arc::new(SystemClock))
    }

    pub fn with_clock(
        config: ProtectionConfig,
        lb_default: LoadBalancerStrategy,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self::with_clock_and_routing(
            config,
            lb_default,
            String::new(),
            RoutingConfig::default(),
            clock,
        )
    }

    /// 携带同区优先与声明式灰度路由配置的构造入口（010）。
    pub fn with_routing(
        config: ProtectionConfig,
        lb_default: LoadBalancerStrategy,
        preferred_zone: String,
        routing: RoutingConfig,
    ) -> Self {
        Self::with_clock_and_routing(
            config,
            lb_default,
            preferred_zone,
            routing,
            Arc::new(SystemClock),
        )
    }

    /// 携带自定义时钟、同区优先与声明式灰度路由配置的完整构造入口（010）。
    pub fn with_clock_and_routing(
        config: ProtectionConfig,
        lb_default: LoadBalancerStrategy,
        preferred_zone: String,
        routing: RoutingConfig,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let active = ActivePolicy {
            config: config.clone(),
            lb_default,
            preferred_zone: preferred_zone.clone(),
            routing: routing.clone(),
            source: "local",
            revision: None,
        };
        Self {
            baseline_config: config,
            baseline_lb: lb_default,
            baseline_preferred_zone: preferred_zone,
            baseline_routing: routing,
            active: RwLock::new(active),
            clock,
            services: RwLock::new(HashMap::new()),
        }
    }

    /// 默认全关闭（零回归形态，供 `MeshRuntime::legacy_default` 使用）。
    pub fn disabled_default() -> Self {
        Self::new(ProtectionConfig::default(), LoadBalancerStrategy::default())
    }

    /// 原子热更新治理策略（008 向后兼容签名，保留本地路由基线）：
    /// 切换 `active` 为 `config_center` 来源并清空服务缓存，新请求按新策略惰性构建，
    /// 存量请求继续持有旧 `Arc<ServiceProtection>` 安全完成。
    pub fn reload(
        &self,
        config: ProtectionConfig,
        lb_default: LoadBalancerStrategy,
        revision: u64,
    ) {
        self.reload_with_routing(
            config,
            lb_default,
            self.baseline_preferred_zone.clone(),
            self.baseline_routing.clone(),
            revision,
        );
    }

    /// 原子热更新治理策略及同区优先 / 声明式路由配置（010，由 `policy_sync` 在远端校验通过后调用）。
    pub fn reload_with_routing(
        &self,
        config: ProtectionConfig,
        lb_default: LoadBalancerStrategy,
        preferred_zone: String,
        routing: RoutingConfig,
        revision: u64,
    ) {
        let service_overrides = config.services.len();
        let routing_services = routing.services.len();
        {
            let mut active = self.active.write().unwrap_or_else(|e| e.into_inner());
            *active = ActivePolicy {
                config,
                lb_default,
                preferred_zone: preferred_zone.clone(),
                routing,
                source: "config_center",
                revision: Some(revision),
            };
            let mut services = self.services.write().unwrap_or_else(|e| e.into_inner());
            services.clear();
        }
        tracing::info!(
            policy_source = "config_center",
            policy_revision = revision,
            default_lb_strategy = ?lb_default,
            preferred_zone = %preferred_zone,
            service_overrides = service_overrides,
            routing_services = routing_services,
            "protection policy reloaded from config center"
        );
    }

    /// 将生效策略平滑回退至启动期本地基线（远端 `policy_key` 被删除时由 `policy_sync` 调用）。
    pub fn reload_local_baseline(&self) {
        {
            let mut active = self.active.write().unwrap_or_else(|e| e.into_inner());
            *active = ActivePolicy {
                config: self.baseline_config.clone(),
                lb_default: self.baseline_lb,
                preferred_zone: self.baseline_preferred_zone.clone(),
                routing: self.baseline_routing.clone(),
                source: "local",
                revision: None,
            };
            let mut services = self.services.write().unwrap_or_else(|e| e.into_inner());
            services.clear();
        }
        tracing::info!(
            policy_source = "local",
            default_lb_strategy = ?self.baseline_lb,
            preferred_zone = %self.baseline_preferred_zone,
            "protection policy reverted to local baseline"
        );
    }

    /// 返回当前生效策略的来源与版本号（`("local", None)` 或 `("config_center", Some(rev))`）。
    pub fn policy_meta(&self) -> (&'static str, Option<u64>) {
        let active = self.active.read().unwrap_or_else(|e| e.into_inner());
        (active.source, active.revision)
    }

    /// 返回启动期不可变本地基线（供 `policy_sync` 合并远端仅覆写部分字段的策略）。
    pub fn baseline(&self) -> (&ProtectionConfig, LoadBalancerStrategy) {
        (&self.baseline_config, self.baseline_lb)
    }

    /// 返回启动期不可变路由基线（`preferred_zone` 与声明式 `RoutingConfig`，010）。
    pub fn routing_baseline(&self) -> (&str, &RoutingConfig) {
        (&self.baseline_preferred_zone, &self.baseline_routing)
    }

    /// 单次短读锁获取当前生效的同区优先配置与指定服务的声明式路由配置（供 `proxy.rs` 使用，010）。
    pub fn routing_context(&self, service: &str) -> (String, Option<ServiceRoutingConfig>) {
        let active = self.active.read().unwrap_or_else(|e| e.into_inner());
        (
            active.preferred_zone.clone(),
            active.routing.services.get(service).cloned(),
        )
    }

    /// 解析指定服务的保护管线（按服务名惰性创建，遵循「服务覆写 > default」合并规则）。
    pub fn resolve(&self, service: &str) -> Arc<ServiceProtection> {
        {
            let r = self.services.read().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = r.get(service) {
                return Arc::clone(existing);
            }
        }
        // 严格遵循 `active` -> `services` 锁序，确保不会与 `reload` 交错插入旧策略缓存
        let active = self.active.read().unwrap_or_else(|e| e.into_inner());
        let mut w = self.services.write().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = w.get(service) {
            return Arc::clone(existing);
        }
        let eff = active.config.resolve_for(service, active.lb_default);
        let sp = Arc::new(ServiceProtection {
            service: service.to_string(),
            lb_strategy: eff.lb_strategy,
            rate_limiter: eff
                .rate_limit
                .enabled
                .then(|| ServiceRateLimiter::new(&eff.rate_limit, Arc::clone(&self.clock))),
            circuit_breaker: eff.circuit_breaker.enabled.then(|| {
                CircuitBreaker::new(
                    service.to_string(),
                    &eff.circuit_breaker,
                    Arc::clone(&self.clock),
                )
            }),
            outlier: eff.outlier_detection.enabled.then(|| {
                OutlierDetector::new(
                    service.to_string(),
                    &eff.outlier_detection,
                    Arc::clone(&self.clock),
                )
            }),
            retry_policy: eff
                .retry
                .enabled
                .then(|| RetryPolicy::new(&eff.retry, Arc::clone(&self.clock))),
        });
        w.insert(service.to_string(), Arc::clone(&sp));
        sp
    }

    /// 快照更新联动：清理所有服务中已从快照离线实例的 outlier 状态（NFR-1）。
    pub fn on_snapshot_updated(&self, active_by_service: &HashMap<String, HashSet<Uuid>>) {
        let empty = HashSet::new();
        let r = self.services.read().unwrap_or_else(|e| e.into_inner());
        for (service, sp) in r.iter() {
            if let Some(outlier) = &sp.outlier {
                let active = active_by_service.get(service).unwrap_or(&empty);
                outlier.retain_instances(active);
            }
        }
    }

    /// 管理面全量态势快照（包含已显式配置或已活跃的服务，按服务名有序）。
    pub fn snapshot_view(&self) -> ProtectionSnapshotView {
        let (default_lb_strategy, policy_source, policy_revision, configured_services) = {
            let active = self.active.read().unwrap_or_else(|e| e.into_inner());
            (
                active.lb_default,
                active.source,
                active.revision,
                active.config.services.keys().cloned().collect::<Vec<_>>(),
            )
        };
        let mut ordered: BTreeMap<String, ServiceProtectionView> = BTreeMap::new();
        {
            let r = self.services.read().unwrap_or_else(|e| e.into_inner());
            for (name, sp) in r.iter() {
                ordered.insert(name.clone(), sp.view());
            }
        }
        for name in configured_services {
            if let std::collections::btree_map::Entry::Vacant(slot) = ordered.entry(name) {
                let sp = self.resolve(slot.key());
                slot.insert(sp.view());
            }
        }
        ProtectionSnapshotView {
            default_lb_strategy,
            policy_source,
            policy_revision,
            services: ordered.into_values().collect(),
        }
    }

    /// 人工复位逃生门：将指定服务的熔断器置回 `Closed` 并清空异常摘除表（幂等）。
    pub fn reset_service(&self, service: &str) -> ResetResult {
        let existing = {
            let r = self.services.read().unwrap_or_else(|e| e.into_inner());
            r.get(service).cloned()
        };
        let Some(sp) = existing else {
            return ResetResult {
                service: service.to_string(),
                existed: false,
                circuit_reset: false,
                cleared_ejected_instances: 0,
            };
        };
        let circuit_reset = sp.circuit_breaker.as_ref().is_some_and(|cb| cb.reset());
        let cleared_ejected_instances = sp.outlier.as_ref().map_or(0, OutlierDetector::reset);
        tracing::warn!(
            service = %service,
            circuit_reset = circuit_reset,
            cleared_ejected_instances = cleared_ejected_instances,
            "protection state manually reset via admin API"
        );
        ResetResult {
            service: service.to_string(),
            existed: true,
            circuit_reset,
            cleared_ejected_instances,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{RateLimitConfig, ServiceProtectionConfig};

    #[test]
    fn reload_switches_active_policy_and_reverts_to_local_baseline() {
        let mgr = ProtectionManager::with_clock(
            ProtectionConfig::default(),
            LoadBalancerStrategy::RoundRobin,
            Arc::new(MockClock::new()),
        );

        // 初始态：local 基线
        assert_eq!(mgr.policy_meta(), ("local", None));
        assert_eq!(mgr.baseline().1, LoadBalancerStrategy::RoundRobin);
        let before = mgr.resolve("orders");
        assert_eq!(before.lb_strategy, LoadBalancerStrategy::RoundRobin);
        assert!(before.rate_limiter.is_none());
        let snap0 = mgr.snapshot_view();
        assert_eq!(snap0.policy_source, "local");
        assert_eq!(snap0.policy_revision, None);
        assert_eq!(snap0.default_lb_strategy, LoadBalancerStrategy::RoundRobin);

        // 热更新为远端策略（启用限流 + 切换 LB 策略）
        let remote_cfg = ProtectionConfig {
            default: ServiceProtectionConfig {
                rate_limit: RateLimitConfig {
                    enabled: true,
                    qps: 1,
                    burst: 1,
                    max_concurrent: 0,
                },
                ..Default::default()
            },
            ..Default::default()
        };
        mgr.reload(remote_cfg, LoadBalancerStrategy::LeastConnections, 7);

        assert_eq!(mgr.policy_meta(), ("config_center", Some(7)));
        // 存量请求持有的旧 Arc 仍保持旧策略不受破坏
        assert_eq!(before.lb_strategy, LoadBalancerStrategy::RoundRobin);
        assert!(before.rate_limiter.is_none());
        // 新请求 resolve 生效新策略（缓存已清空并惰性重建）
        let after = mgr.resolve("orders");
        assert_eq!(after.lb_strategy, LoadBalancerStrategy::LeastConnections);
        assert!(after.rate_limiter.is_some());
        assert!(after.try_acquire_rate_limit().is_ok());
        assert!(after.try_acquire_rate_limit().is_err());

        let snap1 = mgr.snapshot_view();
        assert_eq!(snap1.policy_source, "config_center");
        assert_eq!(snap1.policy_revision, Some(7));
        assert_eq!(
            snap1.default_lb_strategy,
            LoadBalancerStrategy::LeastConnections
        );
        assert_eq!(snap1.services.len(), 1);
        assert!(snap1.services[0].rate_limit.enabled);

        // 回退至本地基线
        mgr.reload_local_baseline();
        assert_eq!(mgr.policy_meta(), ("local", None));
        let reverted = mgr.resolve("orders");
        assert_eq!(reverted.lb_strategy, LoadBalancerStrategy::RoundRobin);
        assert!(reverted.rate_limiter.is_none());
        let snap2 = mgr.snapshot_view();
        assert_eq!(snap2.policy_source, "local");
        assert_eq!(snap2.policy_revision, None);
        assert_eq!(snap2.default_lb_strategy, LoadBalancerStrategy::RoundRobin);
    }

    #[test]
    fn reload_with_routing_switches_and_reverts_routing_context() {
        use crate::config::HeaderRouteRule;

        let base_routing = RoutingConfig {
            services: BTreeMap::from([(
                "svc-a".to_string(),
                ServiceRoutingConfig {
                    fallback_to_any: true,
                    rules: vec![HeaderRouteRule {
                        header: "x-env".to_string(),
                        value: "base".to_string(),
                        match_labels: BTreeMap::from([("version".to_string(), "v1".to_string())]),
                    }],
                },
            )]),
        };
        let mgr = ProtectionManager::with_routing(
            ProtectionConfig::default(),
            LoadBalancerStrategy::RoundRobin,
            "az-a".to_string(),
            base_routing,
        );

        let (zone0, svc0) = mgr.routing_context("svc-a");
        assert_eq!(zone0, "az-a");
        assert!(svc0.as_ref().unwrap().fallback_to_any);
        assert_eq!(svc0.as_ref().unwrap().rules[0].value, "base");

        let remote_routing = RoutingConfig {
            services: BTreeMap::from([(
                "svc-a".to_string(),
                ServiceRoutingConfig {
                    fallback_to_any: false,
                    rules: vec![HeaderRouteRule {
                        header: "x-canary".to_string(),
                        value: "true".to_string(),
                        match_labels: BTreeMap::from([("version".to_string(), "v2".to_string())]),
                    }],
                },
            )]),
        };
        mgr.reload_with_routing(
            ProtectionConfig::default(),
            LoadBalancerStrategy::RoundRobin,
            "az-b".to_string(),
            remote_routing,
            3,
        );

        let (zone1, svc1) = mgr.routing_context("svc-a");
        assert_eq!(zone1, "az-b");
        assert!(!svc1.as_ref().unwrap().fallback_to_any);
        assert_eq!(svc1.as_ref().unwrap().rules[0].header, "x-canary");

        mgr.reload_local_baseline();
        let (zone2, svc2) = mgr.routing_context("svc-a");
        assert_eq!(zone2, "az-a");
        assert!(svc2.as_ref().unwrap().fallback_to_any);
        assert_eq!(svc2.as_ref().unwrap().rules[0].value, "base");
    }
}
