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

use crate::config::{LoadBalancerStrategy, ProtectionConfig};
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

/// 跨服务保护管理器（挂载于 `MeshRuntime`）。
pub struct ProtectionManager {
    config: ProtectionConfig,
    lb_default: LoadBalancerStrategy,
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
        Self {
            config,
            lb_default,
            clock,
            services: RwLock::new(HashMap::new()),
        }
    }

    /// 默认全关闭（零回归形态，供 `MeshRuntime::legacy_default` 使用）。
    pub fn disabled_default() -> Self {
        Self::new(ProtectionConfig::default(), LoadBalancerStrategy::default())
    }

    /// 解析指定服务的保护管线（按服务名惰性创建，遵循「服务覆写 > default」合并规则）。
    pub fn resolve(&self, service: &str) -> Arc<ServiceProtection> {
        {
            let r = self.services.read().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = r.get(service) {
                return Arc::clone(existing);
            }
        }
        let mut w = self.services.write().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = w.get(service) {
            return Arc::clone(existing);
        }
        let eff = self.config.resolve_for(service, self.lb_default);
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
        let mut ordered: BTreeMap<String, ServiceProtectionView> = BTreeMap::new();
        {
            let r = self.services.read().unwrap_or_else(|e| e.into_inner());
            for (name, sp) in r.iter() {
                ordered.insert(name.clone(), sp.view());
            }
        }
        for name in self.config.services.keys() {
            if !ordered.contains_key(name) {
                let sp = self.resolve(name);
                ordered.insert(name.clone(), sp.view());
            }
        }
        ProtectionSnapshotView {
            default_lb_strategy: self.lb_default,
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
