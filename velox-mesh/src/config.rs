//! 配置加载：TOML 文件（可选）+ 环境变量覆盖（`VELOX_MESH__<SECTION>__<FIELD>`）。

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use velox_common::{AuthConfig, LogConfig, ResolvedLevel};

/// `VELOX_MESH__PLUGINS__VERSIONS__<NAME>` 前缀（env 版本声明逐键覆盖，002 §4.8.2）。
const ENV_VERSIONS_PREFIX: &str = "VELOX_MESH__PLUGINS__VERSIONS__";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub registry: RegistryConfig,
    pub proxy: ProxyConfig,
    /// 协议插件配置节（FR-11，002 §4.8；全字段有默认值 = 零回归底线）
    pub plugins: PluginsConfig,
    /// 负载均衡全局默认策略（FR-5/FR-7，005 §4.6；默认 round_robin）
    pub load_balancer: LoadBalancerConfig,
    /// 声明式元数据灰度路由配置节（010；默认空表，零回归）
    pub routing: RoutingConfig,
    /// 流量韧性保护配置节（FR-1~FR-4/FR-7，005 §4.6；默认全关闭，支持按服务覆写）
    pub protection: ProtectionConfig,
    /// 动态治理策略配置中心订阅配置节（FR-1，008；默认关闭）
    pub config_center: ConfigCenterConfig,
    /// 管理面 API Token 鉴权配置节（009；默认关闭，零回归）
    pub auth: AuthConfig,

    /// 日志配置（addlog）：目录/等级；`log_level` 为 load 末尾解析的生效等级
    /// 与来源（不参与 TOML 反序列化，由 resolve_level 填充）。
    pub log: LogConfig,
    #[serde(skip)]
    pub log_level: ResolvedLevel,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub inbound_addr: String,
    pub admin_addr: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            inbound_addr: "0.0.0.0:8100".to_string(),
            admin_addr: "127.0.0.1:8101".to_string(),
        }
    }
}

/// 服务发现模式（FR-6，005 §4.6.1；默认 `watch`，保留 `poll` 逃生门）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryMode {
    #[default]
    Watch,
    Poll,
}

impl DiscoveryMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Watch => "watch",
            Self::Poll => "poll",
        }
    }
}

impl FromStr for DiscoveryMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "watch" => Ok(Self::Watch),
            "poll" => Ok(Self::Poll),
            _ => Err(format!(
                "registry.discovery_mode='{s}' 非法（合法值：watch, poll）"
            )),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct RegistryConfig {
    pub endpoint: String,
    pub poll_secs: u64,
    pub discovery_mode: DiscoveryMode,
    pub watch_timeout_secs: u64,
    pub watch_backoff_base_ms: u64,
    pub watch_backoff_max_ms: u64,
    /// 调用注册中心控制面时可选附带的 Bearer Token（空串 = 不附带；严禁日志泄露）
    pub auth_token: String,
}

/// 凭据脱敏 `Debug`：严禁把 `auth_token` 原文输出至日志或错误堆栈。
impl fmt::Debug for RegistryConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryConfig")
            .field("endpoint", &self.endpoint)
            .field("poll_secs", &self.poll_secs)
            .field("discovery_mode", &self.discovery_mode)
            .field("watch_timeout_secs", &self.watch_timeout_secs)
            .field("watch_backoff_base_ms", &self.watch_backoff_base_ms)
            .field("watch_backoff_max_ms", &self.watch_backoff_max_ms)
            .field("auth_token_set", &!self.auth_token.is_empty())
            .finish()
    }
}

impl Default for RegistryConfig {
    fn default() -> Self {
        Self {
            endpoint: "http://127.0.0.1:8300".to_string(),
            poll_secs: 5,
            discovery_mode: DiscoveryMode::Watch,
            watch_timeout_secs: 30,
            watch_backoff_base_ms: 500,
            watch_backoff_max_ms: 8000,
            auth_token: String::new(),
        }
    }
}

impl RegistryConfig {
    /// 启动期 fail-fast 校验（005 §4.6.3）。
    pub fn validate(&self) -> Result<(), String> {
        if self.poll_secs < 1 {
            return Err(format!(
                "registry.poll_secs={} 越界（合法域 >= 1）",
                self.poll_secs
            ));
        }
        if !(1..=300).contains(&self.watch_timeout_secs) {
            return Err(format!(
                "registry.watch_timeout_secs={} 越界（合法域 1..=300）",
                self.watch_timeout_secs
            ));
        }
        if self.watch_backoff_base_ms < 50 {
            return Err(format!(
                "registry.watch_backoff_base_ms={} 越界（合法域 >= 50）",
                self.watch_backoff_base_ms
            ));
        }
        if self.watch_backoff_max_ms < self.watch_backoff_base_ms {
            return Err(format!(
                "registry.watch_backoff_max_ms={} 小于 registry.watch_backoff_base_ms={}",
                self.watch_backoff_max_ms, self.watch_backoff_base_ms
            ));
        }
        Ok(())
    }
}

/// 配置中心动态治理策略订阅配置节（`[config_center]`，008 FR-1；默认关闭）。
#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct ConfigCenterConfig {
    pub enabled: bool,
    pub endpoint: String,
    pub namespace: String,
    pub policy_key: String,
    pub watch_timeout_secs: u64,
    pub watch_backoff_base_ms: u64,
    pub watch_backoff_max_ms: u64,
    /// 调用配置中心控制面时可选附带的 Bearer Token（空串 = 不附带；严禁日志泄露）
    pub auth_token: String,
}

/// 凭据脱敏 `Debug`：严禁把 `auth_token` 原文输出至日志或错误堆栈。
impl fmt::Debug for ConfigCenterConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigCenterConfig")
            .field("enabled", &self.enabled)
            .field("endpoint", &self.endpoint)
            .field("namespace", &self.namespace)
            .field("policy_key", &self.policy_key)
            .field("watch_timeout_secs", &self.watch_timeout_secs)
            .field("watch_backoff_base_ms", &self.watch_backoff_base_ms)
            .field("watch_backoff_max_ms", &self.watch_backoff_max_ms)
            .field("auth_token_set", &!self.auth_token.is_empty())
            .finish()
    }
}

impl Default for ConfigCenterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: "http://127.0.0.1:8200".to_string(),
            namespace: "velox-mesh".to_string(),
            policy_key: "governance".to_string(),
            watch_timeout_secs: 30,
            watch_backoff_base_ms: 500,
            watch_backoff_max_ms: 8000,
            auth_token: String::new(),
        }
    }
}

impl ConfigCenterConfig {
    /// 启动期 fail-fast 校验（008 FR-1；无论 `enabled` 真假均校验，防止潜在坏配置）。
    pub fn validate(&self) -> Result<(), String> {
        if self.endpoint.trim().is_empty() {
            return Err("config_center.endpoint 不能为空".to_string());
        }
        if self.namespace.is_empty()
            || !self
                .namespace
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!(
                "config_center.namespace='{}' 非法（须非空且仅含 [a-zA-Z0-9_-]）",
                self.namespace
            ));
        }
        if self.policy_key.trim().is_empty() {
            return Err("config_center.policy_key 不能为空".to_string());
        }
        if !(1..=300).contains(&self.watch_timeout_secs) {
            return Err(format!(
                "config_center.watch_timeout_secs={} 越界（合法域 1..=300）",
                self.watch_timeout_secs
            ));
        }
        if self.watch_backoff_base_ms < 50 {
            return Err(format!(
                "config_center.watch_backoff_base_ms={} 越界（合法域 >= 50）",
                self.watch_backoff_base_ms
            ));
        }
        if self.watch_backoff_max_ms < self.watch_backoff_base_ms {
            return Err(format!(
                "config_center.watch_backoff_max_ms={} 小于 config_center.watch_backoff_base_ms={}",
                self.watch_backoff_max_ms, self.watch_backoff_base_ms
            ));
        }
        Ok(())
    }
}

/// 远端 `velox-config` 下发的动态治理策略载荷（008 FR-2/FR-3；010 扩展 `routing`）。
///
/// 全部字段均可选；未提供部分由 `policy_sync` 沿用启动期本地基线合并生效。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DynamicGovernancePolicy {
    pub load_balancer: Option<LoadBalancerConfig>,
    pub protection: Option<ProtectionConfig>,
    pub routing: Option<RoutingConfig>,
}

impl DynamicGovernancePolicy {
    /// 校验远端治理策略合法性（先校验后切换，008 FR-3 / 010）。
    pub fn validate(&self) -> Result<(), String> {
        if let Some(p) = &self.protection {
            p.validate()?;
        }
        if let Some(r) = &self.routing {
            r.validate()?;
        }
        Ok(())
    }
}

/// 负载均衡策略（FR-5，005 §4.6.1；默认 `round_robin`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadBalancerStrategy {
    #[default]
    RoundRobin,
    LeastConnections,
    WeightedRoundRobin,
}

impl FromStr for LoadBalancerStrategy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "round_robin" => Ok(Self::RoundRobin),
            "least_connections" => Ok(Self::LeastConnections),
            "weighted_round_robin" => Ok(Self::WeightedRoundRobin),
            _ => Err(format!(
                "load_balancer.strategy='{s}' 非法（合法值：round_robin, least_connections, weighted_round_robin）"
            )),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct LoadBalancerConfig {
    pub strategy: LoadBalancerStrategy,
    /// 同区优先路由目标可用区（空串 = 不启用同区优先，010 AC-2）
    pub preferred_zone: String,
}

/// 单条基于请求头的声明式元数据路由规则（010 AC-3）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct HeaderRouteRule {
    pub header: String,
    pub value: String,
    pub match_labels: BTreeMap<String, String>,
}

/// 单服务的声明式路由配置（`[routing.services.<service>]`，010 AC-3）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ServiceRoutingConfig {
    /// 标签无匹配健康实例时是否回退全量健康实例（默认 true）
    pub fallback_to_any: bool,
    /// 请求头匹配规则列表（按声明顺序命中第一条）
    #[serde(alias = "header_rules")]
    pub rules: Vec<HeaderRouteRule>,
}

impl Default for ServiceRoutingConfig {
    fn default() -> Self {
        Self {
            fallback_to_any: true,
            rules: Vec::new(),
        }
    }
}

/// 顶层声明式元数据路由配置节（`[routing]`，010 AC-3）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RoutingConfig {
    pub services: BTreeMap<String, ServiceRoutingConfig>,
}

impl RoutingConfig {
    /// 启动期与热更新前 fail-fast 校验：每条 rule 的 header/value 非空、match_labels 非空且键值均非空。
    pub fn validate(&self) -> Result<(), String> {
        for (service, svc_cfg) in &self.services {
            for (idx, rule) in svc_cfg.rules.iter().enumerate() {
                let prefix = format!("routing.services.{service}.rules[{idx}]");
                if rule.header.trim().is_empty() {
                    return Err(format!("{prefix}.header 不能为空"));
                }
                if rule.value.trim().is_empty() {
                    return Err(format!("{prefix}.value 不能为空"));
                }
                if rule.match_labels.is_empty() {
                    return Err(format!("{prefix}.match_labels 不能为空"));
                }
                for (k, v) in &rule.match_labels {
                    if k.trim().is_empty() {
                        return Err(format!("{prefix}.match_labels 存在空键名"));
                    }
                    if v.trim().is_empty() {
                        return Err(format!("{prefix}.match_labels['{k}'] 的值不能为空"));
                    }
                }
            }
        }
        Ok(())
    }
}

/// 服务级限流配置（FR-1，005 §4.6；默认关闭）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RateLimitConfig {
    pub enabled: bool,
    pub qps: u32,
    pub burst: u32,
    pub max_concurrent: usize,
}

/// 服务级熔断器配置（FR-2，005 §4.6；默认关闭）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct CircuitBreakerConfig {
    pub enabled: bool,
    pub window_secs: u64,
    pub min_requests: u64,
    pub failure_rate_threshold: f64,
    pub open_duration_secs: u64,
    pub half_open_max_probes: u32,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            window_secs: 30,
            min_requests: 20,
            failure_rate_threshold: 0.5,
            open_duration_secs: 30,
            half_open_max_probes: 3,
        }
    }
}

/// 实例级异常摘除配置（FR-3，005 §4.6；默认关闭）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct OutlierDetectionConfig {
    pub enabled: bool,
    pub consecutive_failures: u32,
    pub base_ejection_secs: u64,
    pub max_ejection_secs: u64,
    pub max_ejection_percent: u8,
}

impl Default for OutlierDetectionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            consecutive_failures: 5,
            base_ejection_secs: 30,
            max_ejection_secs: 300,
            max_ejection_percent: 50,
        }
    }
}

/// 安全重试与重试预算配置（FR-4，005 §4.6；默认关闭）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RetryConfig {
    pub enabled: bool,
    pub max_retries: u32,
    pub retryable_methods: Vec<String>,
    pub retryable_statuses: Vec<u16>,
    pub budget_ratio: f64,
    pub budget_min_concurrency: u32,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_retries: 1,
            retryable_methods: vec!["GET".to_string(), "HEAD".to_string(), "OPTIONS".to_string()],
            retryable_statuses: vec![502, 503, 504],
            budget_ratio: 0.2,
            budget_min_concurrency: 10,
        }
    }
}

/// 单服务完整保护配置（全局默认节 `[protection.default]`）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ServiceProtectionConfig {
    pub rate_limit: RateLimitConfig,
    pub circuit_breaker: CircuitBreakerConfig,
    pub outlier_detection: OutlierDetectionConfig,
    pub retry: RetryConfig,
}

/// 按服务限流覆写节（显式字段覆写 `default`，缺省继承）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RateLimitOverride {
    pub enabled: Option<bool>,
    pub qps: Option<u32>,
    pub burst: Option<u32>,
    pub max_concurrent: Option<usize>,
}

/// 按服务熔断器覆写节。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CircuitBreakerOverride {
    pub enabled: Option<bool>,
    pub window_secs: Option<u64>,
    pub min_requests: Option<u64>,
    pub failure_rate_threshold: Option<f64>,
    pub open_duration_secs: Option<u64>,
    pub half_open_max_probes: Option<u32>,
}

/// 按服务异常摘除覆写节。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct OutlierDetectionOverride {
    pub enabled: Option<bool>,
    pub consecutive_failures: Option<u32>,
    pub base_ejection_secs: Option<u64>,
    pub max_ejection_secs: Option<u64>,
    pub max_ejection_percent: Option<u8>,
}

/// 按服务重试覆写节。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RetryOverride {
    pub enabled: Option<bool>,
    pub max_retries: Option<u32>,
    pub retryable_methods: Option<Vec<String>>,
    pub retryable_statuses: Option<Vec<u16>>,
    pub budget_ratio: Option<f64>,
    pub budget_min_concurrency: Option<u32>,
}

/// `[protection.services.<service>]` 单服务覆写配置。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ServiceProtectionOverride {
    pub load_balancer_strategy: Option<LoadBalancerStrategy>,
    pub rate_limit: Option<RateLimitOverride>,
    pub circuit_breaker: Option<CircuitBreakerOverride>,
    pub outlier_detection: Option<OutlierDetectionOverride>,
    pub retry: Option<RetryOverride>,
}

/// 合并「服务覆写 > 全局默认」后生效的单服务保护策略。
#[derive(Debug, Clone)]
pub struct EffectiveServiceProtection {
    pub lb_strategy: LoadBalancerStrategy,
    pub rate_limit: RateLimitConfig,
    pub circuit_breaker: CircuitBreakerConfig,
    pub outlier_detection: OutlierDetectionConfig,
    pub retry: RetryConfig,
}

/// 顶层流量韧性保护配置节（`[protection]`，005 §4.6.1）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ProtectionConfig {
    pub default: ServiceProtectionConfig,
    pub services: BTreeMap<String, ServiceProtectionOverride>,
}

impl ProtectionConfig {
    /// 解析指定服务的生效配置：显式字段覆写 `default`，缺省继承 `default`；
    /// `retryable_methods` 统一大写规范化，与 `axum::http::Method` 匹配口径一致。
    pub fn resolve_for(
        &self,
        service: &str,
        lb_default: LoadBalancerStrategy,
    ) -> EffectiveServiceProtection {
        let mut lb_strategy = lb_default;
        let mut rate_limit = self.default.rate_limit.clone();
        let mut circuit_breaker = self.default.circuit_breaker.clone();
        let mut outlier_detection = self.default.outlier_detection.clone();
        let mut retry = self.default.retry.clone();

        if let Some(ov) = self.services.get(service) {
            if let Some(s) = ov.load_balancer_strategy {
                lb_strategy = s;
            }
            if let Some(r) = &ov.rate_limit {
                if let Some(v) = r.enabled {
                    rate_limit.enabled = v;
                }
                if let Some(v) = r.qps {
                    rate_limit.qps = v;
                }
                if let Some(v) = r.burst {
                    rate_limit.burst = v;
                }
                if let Some(v) = r.max_concurrent {
                    rate_limit.max_concurrent = v;
                }
            }
            if let Some(cb) = &ov.circuit_breaker {
                if let Some(v) = cb.enabled {
                    circuit_breaker.enabled = v;
                }
                if let Some(v) = cb.window_secs {
                    circuit_breaker.window_secs = v;
                }
                if let Some(v) = cb.min_requests {
                    circuit_breaker.min_requests = v;
                }
                if let Some(v) = cb.failure_rate_threshold {
                    circuit_breaker.failure_rate_threshold = v;
                }
                if let Some(v) = cb.open_duration_secs {
                    circuit_breaker.open_duration_secs = v;
                }
                if let Some(v) = cb.half_open_max_probes {
                    circuit_breaker.half_open_max_probes = v;
                }
            }
            if let Some(od) = &ov.outlier_detection {
                if let Some(v) = od.enabled {
                    outlier_detection.enabled = v;
                }
                if let Some(v) = od.consecutive_failures {
                    outlier_detection.consecutive_failures = v;
                }
                if let Some(v) = od.base_ejection_secs {
                    outlier_detection.base_ejection_secs = v;
                }
                if let Some(v) = od.max_ejection_secs {
                    outlier_detection.max_ejection_secs = v;
                }
                if let Some(v) = od.max_ejection_percent {
                    outlier_detection.max_ejection_percent = v;
                }
            }
            if let Some(rt) = &ov.retry {
                if let Some(v) = rt.enabled {
                    retry.enabled = v;
                }
                if let Some(v) = rt.max_retries {
                    retry.max_retries = v;
                }
                if let Some(v) = &rt.retryable_methods {
                    retry.retryable_methods = v.clone();
                }
                if let Some(v) = &rt.retryable_statuses {
                    retry.retryable_statuses = v.clone();
                }
                if let Some(v) = rt.budget_ratio {
                    retry.budget_ratio = v;
                }
                if let Some(v) = rt.budget_min_concurrency {
                    retry.budget_min_concurrency = v;
                }
            }
        }

        retry.retryable_methods = retry
            .retryable_methods
            .into_iter()
            .map(|m| m.to_ascii_uppercase())
            .collect();

        EffectiveServiceProtection {
            lb_strategy,
            rate_limit,
            circuit_breaker,
            outlier_detection,
            retry,
        }
    }

    /// 启动期 fail-fast 校验（005 §4.6.3）：校验 `default` 与每个服务覆写合并后的生效配置。
    pub fn validate(&self) -> Result<(), String> {
        validate_service_protection(
            "protection.default",
            &self.default.rate_limit,
            &self.default.circuit_breaker,
            &self.default.outlier_detection,
            &self.default.retry,
        )?;
        for service in self.services.keys() {
            let eff = self.resolve_for(service, LoadBalancerStrategy::default());
            let prefix = format!("protection.services.{service}");
            validate_service_protection(
                &prefix,
                &eff.rate_limit,
                &eff.circuit_breaker,
                &eff.outlier_detection,
                &eff.retry,
            )?;
        }
        Ok(())
    }
}

fn validate_service_protection(
    prefix: &str,
    rl: &RateLimitConfig,
    cb: &CircuitBreakerConfig,
    od: &OutlierDetectionConfig,
    rt: &RetryConfig,
) -> Result<(), String> {
    // rate_limit（仅 enabled=true 时要求至少配置 qps 或 max_concurrent）
    if rl.enabled && rl.qps == 0 && rl.max_concurrent == 0 {
        return Err(format!(
            "{prefix}.rate_limit.enabled=true 时须满足 qps > 0 或 max_concurrent > 0（实际 qps={}, max_concurrent={}）",
            rl.qps, rl.max_concurrent
        ));
    }

    // circuit_breaker
    if !(1..=300).contains(&cb.window_secs) {
        return Err(format!(
            "{prefix}.circuit_breaker.window_secs={} 越界（合法域 1..=300）",
            cb.window_secs
        ));
    }
    if cb.min_requests < 1 {
        return Err(format!(
            "{prefix}.circuit_breaker.min_requests={} 越界（合法域 >= 1）",
            cb.min_requests
        ));
    }
    if !cb.failure_rate_threshold.is_finite()
        || cb.failure_rate_threshold <= 0.0
        || cb.failure_rate_threshold > 1.0
    {
        return Err(format!(
            "{prefix}.circuit_breaker.failure_rate_threshold={} 越界（合法域 (0.0, 1.0]）",
            cb.failure_rate_threshold
        ));
    }
    if cb.open_duration_secs < 1 {
        return Err(format!(
            "{prefix}.circuit_breaker.open_duration_secs={} 越界（合法域 >= 1）",
            cb.open_duration_secs
        ));
    }
    if cb.half_open_max_probes < 1 {
        return Err(format!(
            "{prefix}.circuit_breaker.half_open_max_probes={} 越界（合法域 >= 1）",
            cb.half_open_max_probes
        ));
    }

    // outlier_detection
    if od.consecutive_failures < 1 {
        return Err(format!(
            "{prefix}.outlier_detection.consecutive_failures={} 越界（合法域 >= 1）",
            od.consecutive_failures
        ));
    }
    if od.base_ejection_secs < 1 {
        return Err(format!(
            "{prefix}.outlier_detection.base_ejection_secs={} 越界（合法域 >= 1）",
            od.base_ejection_secs
        ));
    }
    if od.max_ejection_secs < od.base_ejection_secs {
        return Err(format!(
            "{prefix}.outlier_detection.max_ejection_secs={} 小于 base_ejection_secs={}",
            od.max_ejection_secs, od.base_ejection_secs
        ));
    }
    if od.max_ejection_percent > 100 {
        return Err(format!(
            "{prefix}.outlier_detection.max_ejection_percent={} 越界（合法域 0..=100）",
            od.max_ejection_percent
        ));
    }

    // retry
    if rt.max_retries > 5 {
        return Err(format!(
            "{prefix}.retry.max_retries={} 越界（合法域 0..=5）",
            rt.max_retries
        ));
    }
    for method in &rt.retryable_methods {
        let upper = method.to_ascii_uppercase();
        if upper.is_empty() || axum::http::Method::from_bytes(upper.as_bytes()).is_err() {
            return Err(format!(
                "{prefix}.retry.retryable_methods 包含非法 HTTP Method '{method}'"
            ));
        }
    }
    for &code in &rt.retryable_statuses {
        if !(500..=599).contains(&code) {
            return Err(format!(
                "{prefix}.retry.retryable_statuses 包含越界状态码 {code}（合法域 500..=599）"
            ));
        }
    }
    if !rt.budget_ratio.is_finite() || rt.budget_ratio <= 0.0 || rt.budget_ratio > 1.0 {
        return Err(format!(
            "{prefix}.retry.budget_ratio={} 越界（合法域 (0.0, 1.0]）",
            rt.budget_ratio
        ));
    }

    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    pub connect_timeout_secs: u64,
    pub request_timeout_secs: u64,
    /// 流式响应空闲超时（D-4 裁决：默认 60s；合法域 1..=3600，002 §4.8.1）
    pub stream_idle_timeout_secs: u64,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            connect_timeout_secs: 3,
            request_timeout_secs: 30,
            stream_idle_timeout_secs: 60,
        }
    }
}

/// 协议插件配置节（FR-11/C4，002-architecture §4.8）。
///
/// 默认值纪律（NFR-4）：不写任何新配置项 → `enabled=["h1"]`、`versions` 空（不校验）、
/// drain=30s、h3 握手上界 5s、信任锚 webpki-roots——行为等价现状（AC-11/AC-13）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct PluginsConfig {
    /// 初始启用集合；默认 `["h1"]`（零回归底线）。未知名/重复名 → 启动 fail-fast（§4.8.3）
    pub enabled: Vec<String>,
    /// drain 窗口默认值（D-1 裁决 30s）；合法域 1..=3600
    pub drain_timeout_secs: u64,
    /// 可选期望版本映射（AC-11 版本半边，声明-校验语义 §4.8.3）；
    /// 缺省（表省略或空）= 不校验 = 行为等价现状
    pub versions: BTreeMap<String, String>,
    /// h3 插件参数（per-plugin 子表，§4.8.1）
    pub h3: H3PluginConfig,
}

impl Default for PluginsConfig {
    fn default() -> Self {
        Self {
            enabled: vec!["h1".to_string()],
            drain_timeout_secs: 30,
            versions: BTreeMap::new(),
            h3: H3PluginConfig::default(),
        }
    }
}

/// h3 插件参数（§4.8.1）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct H3PluginConfig {
    /// QUIC+TLS 握手上界（秒），超时回退链内下一传输；合法域 1..=60
    pub handshake_timeout_secs: u64,
    /// h3 上游信任锚：空 = webpki-roots 默认根；非空 = PEM 根证书文件路径
    /// （多证书按序加载），路径不存在 fail-fast
    pub tls_ca_pem_path: String,
}

impl Default for H3PluginConfig {
    fn default() -> Self {
        Self {
            handshake_timeout_secs: 5,
            tls_ca_pem_path: String::new(),
        }
    }
}

/// 解析插件启用集合 CSV（`VELOX_MESH__PLUGINS__ENABLED`，§4.8.2）：
/// 逗号分隔、逐项 trim、丢弃空片段。
pub(crate) fn parse_plugin_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// 从 (key, value) 迭代提取版本声明 env 覆盖：取 `VELOX_MESH__PLUGINS__VERSIONS__`
/// 前缀，键名小写化（如 `__H2` → `h2`，§4.8.2）。load 用真实 env，单测注入合成键值。
pub(crate) fn env_versions_map<I>(vars: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut map = BTreeMap::new();
    for (key, value) in vars {
        let Some(name) = key.strip_prefix(ENV_VERSIONS_PREFIX) else {
            continue;
        };
        if name.is_empty() || value.is_empty() {
            continue;
        }
        map.insert(name.to_lowercase(), value);
    }
    map
}

impl PluginsConfig {
    /// 配置校验（02-architecture §4.8.3，启动期 fail-fast 带信息）：
    /// ①未知插件名（列出已知名）②重复名 ③数值越界（drain/idle/handshake）
    /// ④`tls_ca_pem_path` 非空但不可读 ⑤版本声明三态（键已知 + 精确比对 spec_version）。
    /// 软依赖前向声明（a2a 无 h2）不在此处拦截——允许启动，由 registry 告警 + 降级标注。
    pub fn validate(&self) -> Result<(), String> {
        let known: Vec<(&'static str, &'static str)> = crate::plugins::builtin_spec_versions();
        let known_names: Vec<&str> = known.iter().map(|(n, _)| *n).collect();

        // ① 未知名 / ② 重复名（enabled 集合）
        let mut seen = std::collections::BTreeSet::new();
        for name in &self.enabled {
            if !known_names.contains(&name.as_str()) {
                return Err(format!(
                    "未知插件名 '{name}'（已知：{}）",
                    known_names.join(", ")
                ));
            }
            if !seen.insert(name.as_str()) {
                return Err(format!("重复插件声明 '{name}'"));
            }
        }

        // ③ 数值越界（stream_idle_timeout_secs 属 [proxy] 节，由 ProxyConfig::validate 校验）
        if self.drain_timeout_secs == 0 || self.drain_timeout_secs > 3600 {
            return Err(format!(
                "drain_timeout_secs={} 越界（合法域 1..=3600）",
                self.drain_timeout_secs
            ));
        }
        if self.h3.handshake_timeout_secs == 0 || self.h3.handshake_timeout_secs > 60 {
            return Err(format!(
                "h3.handshake_timeout_secs={} 越界（合法域 1..=60）",
                self.h3.handshake_timeout_secs
            ));
        }

        // ④ 信任锚路径可读性（仅可读性；PEM 解析在 h3 插件 start() 期，失败置 failed）
        if !self.h3.tls_ca_pem_path.is_empty() && std::fs::read(&self.h3.tls_ca_pem_path).is_err() {
            return Err(format!(
                "h3.tls_ca_pem_path '{}' 不可读",
                self.h3.tls_ca_pem_path
            ));
        }

        // ⑤ 版本声明（AC-11 版本半边，声明-校验语义）：键已知 + 与编译期 spec_version
        //    精确一致；缺省空表不校验。校验与启用集合解耦（未启用插件同样校验）。
        for (name, declared) in &self.versions {
            let Some((_, actual)) = known.iter().find(|(n, _)| n == name) else {
                return Err(format!(
                    "未知插件名 '{name}'（已知：{}）",
                    known_names.join(", ")
                ));
            };
            if declared != actual {
                return Err(format!(
                    "插件 '{name}' 版本声明失配：期望 '{declared}'，实际（编译期）'{actual}'"
                ));
            }
        }
        Ok(())
    }
}

// `stream_idle_timeout_secs` 属 [proxy] 节，但校验规则由 plugins.validate 统一承载
// 会破坏节归属；故 proxy 校验独立成方法，Config::load 顺序调用两者。
impl ProxyConfig {
    /// `stream_idle_timeout_secs` 越界校验（§4.8.3；归属 [proxy] 节故独立成方法）。
    fn validate(&self) -> Result<(), String> {
        if self.stream_idle_timeout_secs == 0 || self.stream_idle_timeout_secs > 3600 {
            return Err(format!(
                "stream_idle_timeout_secs={} 越界（合法域 1..=3600）",
                self.stream_idle_timeout_secs
            ));
        }
        Ok(())
    }
}

impl Config {
    /// `path` 为命令行传入的配置文件路径；缺省时全部使用默认值。
    pub fn load(path: Option<&str>) -> anyhow::Result<Self> {
        let mut cfg: Config = match path {
            Some(p) => {
                let raw = std::fs::read_to_string(p)
                    .map_err(|e| anyhow::anyhow!("读取配置文件 {p} 失败：{e}"))?;
                toml::from_str(&raw).map_err(|e| anyhow::anyhow!("解析配置文件 {p} 失败：{e}"))?
            }
            None => Config::default(),
        };

        if let Some(v) = env_override("VELOX_MESH__SERVER__INBOUND_ADDR") {
            cfg.server.inbound_addr = v;
        }
        if let Some(v) = env_override("VELOX_MESH__SERVER__ADMIN_ADDR") {
            cfg.server.admin_addr = v;
        }
        if let Some(v) = env_override("VELOX_MESH__REGISTRY__ENDPOINT") {
            cfg.registry.endpoint = v;
        }
        if let Some(v) = env_override("VELOX_MESH__REGISTRY__POLL_SECS") {
            cfg.registry.poll_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 POLL_SECS：'{v}'"))?;
        }
        if let Some(v) = env_override("VELOX_MESH__PROXY__CONNECT_TIMEOUT_SECS") {
            cfg.proxy.connect_timeout_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 CONNECT_TIMEOUT_SECS：'{v}'"))?;
        }
        if let Some(v) = env_override("VELOX_MESH__PROXY__REQUEST_TIMEOUT_SECS") {
            cfg.proxy.request_timeout_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 REQUEST_TIMEOUT_SECS：'{v}'"))?;
        }
        if let Some(v) = env_override("VELOX_MESH__PROXY__STREAM_IDLE_TIMEOUT_SECS") {
            cfg.proxy.stream_idle_timeout_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 STREAM_IDLE_TIMEOUT_SECS：'{v}'"))?;
        }

        // 插件节 env 覆盖（002 §4.8.2，沿用 VELOX_MESH__ 双下划线分层惯例）
        if let Some(v) = env_override("VELOX_MESH__PLUGINS__ENABLED") {
            cfg.plugins.enabled = parse_plugin_list(&v);
        }
        if let Some(v) = env_override("VELOX_MESH__PLUGINS__DRAIN_TIMEOUT_SECS") {
            cfg.plugins.drain_timeout_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 PLUGINS__DRAIN_TIMEOUT_SECS：'{v}'"))?;
        }
        if let Some(v) = env_override("VELOX_MESH__PLUGINS__H3__HANDSHAKE_TIMEOUT_SECS") {
            cfg.plugins.h3.handshake_timeout_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 PLUGINS__H3__HANDSHAKE_TIMEOUT_SECS：'{v}'"))?;
        }
        if let Some(v) = env_override("VELOX_MESH__PLUGINS__H3__TLS_CA_PEM_PATH") {
            cfg.plugins.h3.tls_ca_pem_path = v;
        }
        // 版本映射逐键覆盖（键名小写化；env 声明与 TOML 声明同语义、同校验）
        for (name, value) in env_versions_map(std::env::vars()) {
            cfg.plugins.versions.insert(name, value);
        }

        // 005 watch / 负载均衡 / 流量韧性保护默认节 env 覆盖（§4.6.2）
        cfg.apply_resilience_env_overrides(env_override)?;

        // 插件节校验 fail-fast（§4.8.3 五条；开发规范 4：启动期带信息快速失败）
        if let Err(msg) = cfg.plugins.validate() {
            return Err(anyhow::anyhow!("插件配置非法：{msg}"));
        }
        if let Err(msg) = cfg.proxy.validate() {
            return Err(anyhow::anyhow!("proxy 配置非法：{msg}"));
        }
        // 005 registry watch 与保护配置校验 fail-fast（§4.6.3）
        if let Err(msg) = cfg.registry.validate() {
            return Err(anyhow::anyhow!("registry 配置非法：{msg}"));
        }
        if let Err(msg) = cfg.protection.validate() {
            return Err(anyhow::anyhow!("protection 配置非法：{msg}"));
        }
        // 008 config_center 配置校验 fail-fast（FR-1；无论 enabled 真假均校验）
        if let Err(msg) = cfg.config_center.validate() {
            return Err(anyhow::anyhow!("config_center 配置非法：{msg}"));
        }
        // 009 管理面鉴权配置校验 fail-fast
        if let Err(msg) = cfg.auth.validate() {
            return Err(anyhow::anyhow!("auth 配置非法：{msg}"));
        }
        // 010 声明式元数据路由配置校验 fail-fast
        if let Err(msg) = cfg.routing.validate() {
            return Err(anyhow::anyhow!("routing 配置非法：{msg}"));
        }

        // 日志目录 env 覆盖（沿用非空 env_override 惯例）；level 不经该 helper，
        // 由 resolve_level 直接读 var_os（保留空串语义，见 velox-common log 组件 §4.4）
        if let Some(v) = env_override("VELOX_MESH__LOG__DIR") {
            cfg.log.dir = v;
        }
        // 等级链解析（addlog）：失败 fail-fast（AC-10），真实配置路径作为文件来源上下文
        let abs_path = path.map(|p| velox_common::absolutize(std::path::Path::new(p)));
        cfg.log_level = velox_common::resolve_level(&cfg.log, abs_path.as_deref(), "MESH")?;

        Ok(cfg)
    }

    /// 将 005 新增的 registry watch / load_balancer / protection.default 环境变量覆盖应用到配置。
    /// 抽取 `get_env` 注入点以便单测无副作用验证，不修改进程全局 env。
    pub(crate) fn apply_resilience_env_overrides<F>(&mut self, mut get_env: F) -> anyhow::Result<()>
    where
        F: FnMut(&str) -> Option<String>,
    {
        if let Some(v) = get_env("VELOX_MESH__REGISTRY__DISCOVERY_MODE") {
            self.registry.discovery_mode = v
                .parse()
                .map_err(|e| anyhow::anyhow!("非法 REGISTRY__DISCOVERY_MODE：{e}"))?;
        }
        if let Some(v) = get_env("VELOX_MESH__REGISTRY__WATCH_TIMEOUT_SECS") {
            self.registry.watch_timeout_secs = parse_env("REGISTRY__WATCH_TIMEOUT_SECS", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__REGISTRY__WATCH_BACKOFF_BASE_MS") {
            self.registry.watch_backoff_base_ms = parse_env("REGISTRY__WATCH_BACKOFF_BASE_MS", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__REGISTRY__WATCH_BACKOFF_MAX_MS") {
            self.registry.watch_backoff_max_ms = parse_env("REGISTRY__WATCH_BACKOFF_MAX_MS", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__REGISTRY__AUTH_TOKEN") {
            self.registry.auth_token = v;
        }

        if let Some(v) = get_env("VELOX_MESH__LOAD_BALANCER__STRATEGY") {
            self.load_balancer.strategy = v
                .parse()
                .map_err(|e| anyhow::anyhow!("非法 LOAD_BALANCER__STRATEGY：{e}"))?;
        }
        if let Some(v) = get_env("VELOX_MESH__LOAD_BALANCER__PREFERRED_ZONE") {
            self.load_balancer.preferred_zone = v.trim().to_string();
        }

        // protection.default.rate_limit
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__ENABLED") {
            self.protection.default.rate_limit.enabled =
                parse_env_bool("PROTECTION__DEFAULT__RATE_LIMIT__ENABLED", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__QPS") {
            self.protection.default.rate_limit.qps =
                parse_env("PROTECTION__DEFAULT__RATE_LIMIT__QPS", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__BURST") {
            self.protection.default.rate_limit.burst =
                parse_env("PROTECTION__DEFAULT__RATE_LIMIT__BURST", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__MAX_CONCURRENT") {
            self.protection.default.rate_limit.max_concurrent =
                parse_env("PROTECTION__DEFAULT__RATE_LIMIT__MAX_CONCURRENT", &v)?;
        }

        // protection.default.circuit_breaker
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__ENABLED") {
            self.protection.default.circuit_breaker.enabled =
                parse_env_bool("PROTECTION__DEFAULT__CIRCUIT_BREAKER__ENABLED", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__WINDOW_SECS") {
            self.protection.default.circuit_breaker.window_secs =
                parse_env("PROTECTION__DEFAULT__CIRCUIT_BREAKER__WINDOW_SECS", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__MIN_REQUESTS") {
            self.protection.default.circuit_breaker.min_requests =
                parse_env("PROTECTION__DEFAULT__CIRCUIT_BREAKER__MIN_REQUESTS", &v)?;
        }
        if let Some(v) =
            get_env("VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__FAILURE_RATE_THRESHOLD")
        {
            self.protection
                .default
                .circuit_breaker
                .failure_rate_threshold = parse_env(
                "PROTECTION__DEFAULT__CIRCUIT_BREAKER__FAILURE_RATE_THRESHOLD",
                &v,
            )?;
        }
        if let Some(v) =
            get_env("VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__OPEN_DURATION_SECS")
        {
            self.protection.default.circuit_breaker.open_duration_secs = parse_env(
                "PROTECTION__DEFAULT__CIRCUIT_BREAKER__OPEN_DURATION_SECS",
                &v,
            )?;
        }
        if let Some(v) =
            get_env("VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__HALF_OPEN_MAX_PROBES")
        {
            self.protection.default.circuit_breaker.half_open_max_probes = parse_env(
                "PROTECTION__DEFAULT__CIRCUIT_BREAKER__HALF_OPEN_MAX_PROBES",
                &v,
            )?;
        }

        // protection.default.outlier_detection
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__OUTLIER_DETECTION__ENABLED") {
            self.protection.default.outlier_detection.enabled =
                parse_env_bool("PROTECTION__DEFAULT__OUTLIER_DETECTION__ENABLED", &v)?;
        }
        if let Some(v) =
            get_env("VELOX_MESH__PROTECTION__DEFAULT__OUTLIER_DETECTION__CONSECUTIVE_FAILURES")
        {
            self.protection
                .default
                .outlier_detection
                .consecutive_failures = parse_env(
                "PROTECTION__DEFAULT__OUTLIER_DETECTION__CONSECUTIVE_FAILURES",
                &v,
            )?;
        }
        if let Some(v) =
            get_env("VELOX_MESH__PROTECTION__DEFAULT__OUTLIER_DETECTION__BASE_EJECTION_SECS")
        {
            self.protection.default.outlier_detection.base_ejection_secs = parse_env(
                "PROTECTION__DEFAULT__OUTLIER_DETECTION__BASE_EJECTION_SECS",
                &v,
            )?;
        }
        if let Some(v) =
            get_env("VELOX_MESH__PROTECTION__DEFAULT__OUTLIER_DETECTION__MAX_EJECTION_SECS")
        {
            self.protection.default.outlier_detection.max_ejection_secs = parse_env(
                "PROTECTION__DEFAULT__OUTLIER_DETECTION__MAX_EJECTION_SECS",
                &v,
            )?;
        }
        if let Some(v) =
            get_env("VELOX_MESH__PROTECTION__DEFAULT__OUTLIER_DETECTION__MAX_EJECTION_PERCENT")
        {
            self.protection
                .default
                .outlier_detection
                .max_ejection_percent = parse_env(
                "PROTECTION__DEFAULT__OUTLIER_DETECTION__MAX_EJECTION_PERCENT",
                &v,
            )?;
        }

        // protection.default.retry
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__RETRY__ENABLED") {
            self.protection.default.retry.enabled =
                parse_env_bool("PROTECTION__DEFAULT__RETRY__ENABLED", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__RETRY__MAX_RETRIES") {
            self.protection.default.retry.max_retries =
                parse_env("PROTECTION__DEFAULT__RETRY__MAX_RETRIES", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__RETRY__BUDGET_RATIO") {
            self.protection.default.retry.budget_ratio =
                parse_env("PROTECTION__DEFAULT__RETRY__BUDGET_RATIO", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__PROTECTION__DEFAULT__RETRY__BUDGET_MIN_CONCURRENCY") {
            self.protection.default.retry.budget_min_concurrency =
                parse_env("PROTECTION__DEFAULT__RETRY__BUDGET_MIN_CONCURRENCY", &v)?;
        }

        // 008 config_center
        if let Some(v) = get_env("VELOX_MESH__CONFIG_CENTER__ENABLED") {
            self.config_center.enabled = parse_env_bool("CONFIG_CENTER__ENABLED", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__CONFIG_CENTER__ENDPOINT") {
            self.config_center.endpoint = v;
        }
        if let Some(v) = get_env("VELOX_MESH__CONFIG_CENTER__NAMESPACE") {
            self.config_center.namespace = v;
        }
        if let Some(v) = get_env("VELOX_MESH__CONFIG_CENTER__POLICY_KEY") {
            self.config_center.policy_key = v;
        }
        if let Some(v) = get_env("VELOX_MESH__CONFIG_CENTER__WATCH_TIMEOUT_SECS") {
            self.config_center.watch_timeout_secs =
                parse_env("CONFIG_CENTER__WATCH_TIMEOUT_SECS", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__CONFIG_CENTER__WATCH_BACKOFF_BASE_MS") {
            self.config_center.watch_backoff_base_ms =
                parse_env("CONFIG_CENTER__WATCH_BACKOFF_BASE_MS", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__CONFIG_CENTER__WATCH_BACKOFF_MAX_MS") {
            self.config_center.watch_backoff_max_ms =
                parse_env("CONFIG_CENTER__WATCH_BACKOFF_MAX_MS", &v)?;
        }
        if let Some(v) = get_env("VELOX_MESH__CONFIG_CENTER__AUTH_TOKEN") {
            self.config_center.auth_token = v;
        }

        // 009 管理面 API Token 鉴权 env 覆盖（VELOX_MESH__AUTH__{ENABLED,TOKENS,PROTECT_READS}）
        velox_common::auth::apply_auth_env_with(&mut self.auth, "MESH", &mut get_env)
            .map_err(|msg| anyhow::anyhow!("auth 配置非法：{msg}"))?;

        Ok(())
    }
}

fn env_override(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

fn parse_env<T: FromStr>(key: &str, raw: &str) -> anyhow::Result<T> {
    raw.trim()
        .parse::<T>()
        .map_err(|_| anyhow::anyhow!("非法 {key}：'{raw}'"))
}

fn parse_env_bool(key: &str, raw: &str) -> anyhow::Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(anyhow::anyhow!("非法 {key}：'{raw}'（期望 true/false）")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// UUID 隔离临时 TOML 配置文件（用例间互不干扰）。
    fn write_toml(body: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("velox-mesh-cfg-{}.toml", uuid::Uuid::new_v4()));
        std::fs::write(&path, body).unwrap();
        path
    }

    fn load_from(body: &str) -> Result<Config, String> {
        let path = write_toml(body);
        let out = Config::load(Some(path.to_str().unwrap())).map_err(|e| e.to_string());
        let _ = std::fs::remove_file(&path);
        out
    }

    #[test]
    fn defaults_are_valid_socket_addrs() {
        let cfg = Config::load(None).unwrap();
        cfg.server
            .inbound_addr
            .parse::<std::net::SocketAddr>()
            .unwrap();
        cfg.server
            .admin_addr
            .parse::<std::net::SocketAddr>()
            .unwrap();
        assert_eq!(cfg.registry.poll_secs, 5);
    }

    /// §6.4.3 快照断言：新字段默认值锚（enabled=["h1"]、versions 空、drain=30、
    /// idle=60、handshake=5、信任锚空）+ 既有字段默认值不变（AC-11/AC-13）。
    #[test]
    fn plugin_defaults_anchor() {
        let cfg = Config::load(None).unwrap();
        assert_eq!(cfg.plugins.enabled, vec!["h1".to_string()]);
        assert!(cfg.plugins.versions.is_empty(), "缺省版本声明 = 不校验");
        assert_eq!(cfg.plugins.drain_timeout_secs, 30);
        assert_eq!(cfg.plugins.h3.handshake_timeout_secs, 5);
        assert_eq!(cfg.plugins.h3.tls_ca_pem_path, "");
        assert_eq!(cfg.proxy.stream_idle_timeout_secs, 60);
        // 既有锚不变
        assert_eq!(cfg.proxy.connect_timeout_secs, 3);
        assert_eq!(cfg.proxy.request_timeout_secs, 30);
    }

    #[test]
    fn env_overrides_apply() {
        // 注：环境变量在并发测试中可能互相影响，此处仅验证存在性逻辑；端到端覆盖见集成测试
        assert!(env_override("VELOX_MESH__NON_EXISTENT_KEY").is_none());
    }

    // —— §6.1：CSV 解析与版本 env 键映射（纯函数，进程 env 无关，并发安全） ——

    #[test]
    fn parse_plugin_list_splits_csv_and_trims() {
        assert_eq!(parse_plugin_list("h1"), vec!["h1".to_string()]);
        assert_eq!(
            parse_plugin_list("h1, h2 ,,h3"),
            vec!["h1".to_string(), "h2".to_string(), "h3".to_string()]
        );
        assert!(parse_plugin_list("  , , ").is_empty());
    }

    #[test]
    fn env_versions_map_lowercases_keys_and_filters_prefix() {
        let map = env_versions_map([
            (
                "VELOX_MESH__PLUGINS__VERSIONS__H2".to_string(),
                "RFC 9113".to_string(),
            ),
            (
                "VELOX_MESH__PLUGINS__VERSIONS__A2A".to_string(),
                "1.0.0".to_string(),
            ),
            ("VELOX_MESH__OTHER__X".to_string(), "1".to_string()),
            (
                "VELOX_MESH__PLUGINS__VERSIONS__".to_string(),
                "orphan".to_string(),
            ),
        ]);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("h2").map(String::as_str), Some("RFC 9113"));
        assert_eq!(map.get("a2a").map(String::as_str), Some("1.0.0"));
    }

    // —— §6.1：fail-fast 校验（未知/重复/越界/CA 路径） ——

    #[test]
    fn unknown_plugin_name_fails_fast() {
        let err = load_from("[plugins]\nenabled = [\"h1\", \"grpc-web\"]").unwrap_err();
        assert!(err.contains("未知插件名 'grpc-web'"), "{err}");
        assert!(err.contains("h1, h2, h3, a2a, mcp"), "须列出已知名：{err}");
    }

    #[test]
    fn duplicate_plugin_name_fails_fast() {
        let err = load_from("[plugins]\nenabled = [\"h1\", \"h1\"]").unwrap_err();
        assert!(err.contains("重复插件声明 'h1'"), "{err}");
    }

    #[test]
    fn drain_timeout_out_of_range_fails_fast() {
        assert!(load_from("[plugins]\ndrain_timeout_secs = 0").is_err());
        assert!(load_from("[plugins]\ndrain_timeout_secs = 3601").is_err());
        assert!(load_from("[plugins]\ndrain_timeout_secs = 1").is_ok());
        assert!(load_from("[plugins]\ndrain_timeout_secs = 3600").is_ok());
    }

    #[test]
    fn stream_idle_timeout_out_of_range_fails_fast() {
        assert!(load_from("[proxy]\nstream_idle_timeout_secs = 0").is_err());
        assert!(load_from("[proxy]\nstream_idle_timeout_secs = 3601").is_err());
        assert!(load_from("[proxy]\nstream_idle_timeout_secs = 1").is_ok());
    }

    #[test]
    fn h3_handshake_timeout_out_of_range_fails_fast() {
        assert!(load_from("[plugins.h3]\nhandshake_timeout_secs = 0").is_err());
        assert!(load_from("[plugins.h3]\nhandshake_timeout_secs = 61").is_err());
        assert!(load_from("[plugins.h3]\nhandshake_timeout_secs = 60").is_ok());
    }

    #[test]
    fn tls_ca_pem_path_unreadable_fails_fast() {
        let err =
            load_from("[plugins.h3]\ntls_ca_pem_path = \"/nonexistent/dir/no.pem\"").unwrap_err();
        assert!(err.contains("不可读"), "{err}");
        // 可读文件通过（内容合法性由 h3 start() 解析期把关）
        let path = write_toml("[plugins.h3]\ntls_ca_pem_path = \"\" ");
        assert!(Config::load(Some(path.to_str().unwrap())).is_ok());
        let _ = std::fs::remove_file(path);
    }

    // —— §6.1：版本声明三态（AC-11 版本半边；02 §4.8.3） ——

    #[test]
    fn version_declaration_matching_compiled_meta_succeeds() {
        // 一致生效：声明值 == 编译期 PluginMeta.spec_version
        let h2_version = crate::plugins::builtin_spec_versions()
            .into_iter()
            .find(|(n, _)| *n == "h2")
            .map(|(_, v)| v)
            .unwrap()
            .to_string();
        let body = format!("[plugins.versions]\nh2 = \"{h2_version}\"\n");
        assert!(load_from(&body).is_ok());
    }

    #[test]
    fn version_declaration_mismatch_fails_fast_with_names() {
        // 失配 fail-fast：消息含插件名/期望值（声明）/实际值（编译期）
        let err = load_from("[plugins.versions]\nh2 = \"RFC 9999\"").unwrap_err();
        assert!(err.contains("插件 'h2'"), "{err}");
        assert!(err.contains("期望 'RFC 9999'"), "{err}");
        assert!(err.contains("实际（编译期）'RFC 9113'"), "{err}");
    }

    #[test]
    fn version_declaration_absent_skips_validation() {
        // 缺省不声明 = 不校验 = 等价现状（NFR-4）：空表 + 非启用插件同样不校验
        assert!(load_from("").is_ok());
        assert!(load_from("[plugins]\nenabled = [\"h1\"]").is_ok());
    }

    #[test]
    fn version_declaration_unknown_key_fails_fast() {
        let err = load_from("[plugins.versions]\nbogus = \"x\"").unwrap_err();
        assert!(err.contains("未知插件名 'bogus'"), "{err}");
    }

    #[test]
    fn version_declaration_validates_even_for_disabled_plugin() {
        // 校验与启用集合解耦（02 §4.8.3.1）：未启用插件的声明同样校验
        let err = load_from("[plugins.versions]\nh3 = \"WRONG\"").unwrap_err();
        assert!(err.contains("插件 'h3'"), "{err}");
    }

    // —— 005 TC-7.1：零配置默认值向后兼容 ——

    #[test]
    fn resilience_and_watch_defaults_anchor() {
        let cfg = Config::load(None).unwrap();
        assert_eq!(cfg.registry.endpoint, "http://127.0.0.1:8300");
        assert_eq!(cfg.registry.poll_secs, 5);
        assert_eq!(cfg.registry.discovery_mode, DiscoveryMode::Watch);
        assert_eq!(cfg.registry.discovery_mode.as_str(), "watch");
        assert_eq!(DiscoveryMode::Poll.as_str(), "poll");
        assert_eq!(cfg.registry.watch_timeout_secs, 30);
        assert_eq!(cfg.registry.watch_backoff_base_ms, 500);
        assert_eq!(cfg.registry.watch_backoff_max_ms, 8000);

        assert_eq!(cfg.load_balancer.strategy, LoadBalancerStrategy::RoundRobin);

        let d = &cfg.protection.default;
        assert!(!d.rate_limit.enabled);
        assert_eq!(d.rate_limit.qps, 0);
        assert_eq!(d.rate_limit.burst, 0);
        assert_eq!(d.rate_limit.max_concurrent, 0);

        assert!(!d.circuit_breaker.enabled);
        assert_eq!(d.circuit_breaker.window_secs, 30);
        assert_eq!(d.circuit_breaker.min_requests, 20);
        assert!((d.circuit_breaker.failure_rate_threshold - 0.5).abs() < f64::EPSILON);
        assert_eq!(d.circuit_breaker.open_duration_secs, 30);
        assert_eq!(d.circuit_breaker.half_open_max_probes, 3);

        assert!(!d.outlier_detection.enabled);
        assert_eq!(d.outlier_detection.consecutive_failures, 5);
        assert_eq!(d.outlier_detection.base_ejection_secs, 30);
        assert_eq!(d.outlier_detection.max_ejection_secs, 300);
        assert_eq!(d.outlier_detection.max_ejection_percent, 50);

        assert!(!d.retry.enabled);
        assert_eq!(d.retry.max_retries, 1);
        assert_eq!(
            d.retry.retryable_methods,
            vec!["GET".to_string(), "HEAD".to_string(), "OPTIONS".to_string()]
        );
        assert_eq!(d.retry.retryable_statuses, vec![502, 503, 504]);
        assert!((d.retry.budget_ratio - 0.2).abs() < f64::EPSILON);
        assert_eq!(d.retry.budget_min_concurrency, 10);
        assert!(cfg.protection.services.is_empty());
    }

    // —— 005 TC-7.2：按服务覆写继承合并与 ENV 覆盖 ——

    #[test]
    fn service_protection_override_merges_with_default() {
        let toml = r#"
[load_balancer]
strategy = "weighted_round_robin"

[protection.default.rate_limit]
enabled = true
qps = 100
burst = 120
max_concurrent = 40

[protection.default.circuit_breaker]
enabled = true
window_secs = 20
min_requests = 15
failure_rate_threshold = 0.4
open_duration_secs = 25
half_open_max_probes = 2

[protection.default.outlier_detection]
enabled = true
consecutive_failures = 4
base_ejection_secs = 15
max_ejection_secs = 120
max_ejection_percent = 40

[protection.default.retry]
enabled = true
max_retries = 2
retryable_methods = ["get", "HEAD"]
retryable_statuses = [502, 503]
budget_ratio = 0.25
budget_min_concurrency = 8

[protection.services.svc-a]
load_balancer_strategy = "least_connections"

[protection.services.svc-a.rate_limit]
qps = 50

[protection.services.svc-a.circuit_breaker]
enabled = false
open_duration_secs = 60

[protection.services.svc-a.outlier_detection]
consecutive_failures = 2

[protection.services.svc-a.retry]
max_retries = 3
retryable_methods = ["get", "options"]
"#;
        let cfg = load_from(toml).unwrap();

        // svc-a 仅覆写显式字段，未写字段继承 default
        let eff_a = cfg
            .protection
            .resolve_for("svc-a", cfg.load_balancer.strategy);
        assert_eq!(eff_a.lb_strategy, LoadBalancerStrategy::LeastConnections);
        assert!(eff_a.rate_limit.enabled);
        assert_eq!(eff_a.rate_limit.qps, 50);
        assert_eq!(eff_a.rate_limit.burst, 120);
        assert_eq!(eff_a.rate_limit.max_concurrent, 40);

        assert!(!eff_a.circuit_breaker.enabled);
        assert_eq!(eff_a.circuit_breaker.window_secs, 20);
        assert_eq!(eff_a.circuit_breaker.min_requests, 15);
        assert_eq!(eff_a.circuit_breaker.open_duration_secs, 60);
        assert_eq!(eff_a.circuit_breaker.half_open_max_probes, 2);

        assert!(eff_a.outlier_detection.enabled);
        assert_eq!(eff_a.outlier_detection.consecutive_failures, 2);
        assert_eq!(eff_a.outlier_detection.base_ejection_secs, 15);
        assert_eq!(eff_a.outlier_detection.max_ejection_secs, 120);
        assert_eq!(eff_a.outlier_detection.max_ejection_percent, 40);

        assert!(eff_a.retry.enabled);
        assert_eq!(eff_a.retry.max_retries, 3);
        assert_eq!(
            eff_a.retry.retryable_methods,
            vec!["GET".to_string(), "OPTIONS".to_string()]
        );
        assert_eq!(eff_a.retry.retryable_statuses, vec![502, 503]);
        assert!((eff_a.retry.budget_ratio - 0.25).abs() < f64::EPSILON);
        assert_eq!(eff_a.retry.budget_min_concurrency, 8);

        // 其他服务沿用全局 default 与全局 LB 策略
        let eff_b = cfg
            .protection
            .resolve_for("svc-b", cfg.load_balancer.strategy);
        assert_eq!(eff_b.lb_strategy, LoadBalancerStrategy::WeightedRoundRobin);
        assert_eq!(eff_b.rate_limit.qps, 100);
        assert!(eff_b.circuit_breaker.enabled);
        assert_eq!(eff_b.outlier_detection.consecutive_failures, 4);
        assert_eq!(eff_b.retry.max_retries, 2);
        assert_eq!(
            eff_b.retry.retryable_methods,
            vec!["GET".to_string(), "HEAD".to_string()]
        );
    }

    #[test]
    fn resilience_env_overrides_take_precedence_over_toml() {
        let mut cfg = load_from(
            r#"
[registry]
discovery_mode = "watch"
watch_timeout_secs = 20

[load_balancer]
strategy = "round_robin"

[protection.default.rate_limit]
enabled = false
qps = 10
"#,
        )
        .unwrap();

        let env: BTreeMap<&str, &str> = BTreeMap::from([
            ("VELOX_MESH__REGISTRY__DISCOVERY_MODE", "POLL"),
            ("VELOX_MESH__REGISTRY__WATCH_TIMEOUT_SECS", "45"),
            ("VELOX_MESH__REGISTRY__WATCH_BACKOFF_BASE_MS", "100"),
            ("VELOX_MESH__REGISTRY__WATCH_BACKOFF_MAX_MS", "2000"),
            ("VELOX_MESH__LOAD_BALANCER__STRATEGY", "least_connections"),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__ENABLED",
                "true",
            ),
            ("VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__QPS", "200"),
            ("VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__BURST", "250"),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__MAX_CONCURRENT",
                "64",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__ENABLED",
                "true",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__WINDOW_SECS",
                "60",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__MIN_REQUESTS",
                "12",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__FAILURE_RATE_THRESHOLD",
                "0.75",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__OPEN_DURATION_SECS",
                "45",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__HALF_OPEN_MAX_PROBES",
                "5",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__OUTLIER_DETECTION__ENABLED",
                "true",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__OUTLIER_DETECTION__CONSECUTIVE_FAILURES",
                "3",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__OUTLIER_DETECTION__BASE_EJECTION_SECS",
                "20",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__OUTLIER_DETECTION__MAX_EJECTION_SECS",
                "180",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__OUTLIER_DETECTION__MAX_EJECTION_PERCENT",
                "60",
            ),
            ("VELOX_MESH__PROTECTION__DEFAULT__RETRY__ENABLED", "true"),
            ("VELOX_MESH__PROTECTION__DEFAULT__RETRY__MAX_RETRIES", "3"),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__RETRY__BUDGET_RATIO",
                "0.3",
            ),
            (
                "VELOX_MESH__PROTECTION__DEFAULT__RETRY__BUDGET_MIN_CONCURRENCY",
                "15",
            ),
        ]);

        cfg.apply_resilience_env_overrides(|k| env.get(k).map(|v| (*v).to_string()))
            .unwrap();
        cfg.registry.validate().unwrap();
        cfg.protection.validate().unwrap();

        assert_eq!(cfg.registry.discovery_mode, DiscoveryMode::Poll);
        assert_eq!(cfg.registry.watch_timeout_secs, 45);
        assert_eq!(cfg.registry.watch_backoff_base_ms, 100);
        assert_eq!(cfg.registry.watch_backoff_max_ms, 2000);
        assert_eq!(
            cfg.load_balancer.strategy,
            LoadBalancerStrategy::LeastConnections
        );

        let d = &cfg.protection.default;
        assert!(d.rate_limit.enabled);
        assert_eq!(d.rate_limit.qps, 200);
        assert_eq!(d.rate_limit.burst, 250);
        assert_eq!(d.rate_limit.max_concurrent, 64);

        assert!(d.circuit_breaker.enabled);
        assert_eq!(d.circuit_breaker.window_secs, 60);
        assert_eq!(d.circuit_breaker.min_requests, 12);
        assert!((d.circuit_breaker.failure_rate_threshold - 0.75).abs() < f64::EPSILON);
        assert_eq!(d.circuit_breaker.open_duration_secs, 45);
        assert_eq!(d.circuit_breaker.half_open_max_probes, 5);

        assert!(d.outlier_detection.enabled);
        assert_eq!(d.outlier_detection.consecutive_failures, 3);
        assert_eq!(d.outlier_detection.base_ejection_secs, 20);
        assert_eq!(d.outlier_detection.max_ejection_secs, 180);
        assert_eq!(d.outlier_detection.max_ejection_percent, 60);

        assert!(d.retry.enabled);
        assert_eq!(d.retry.max_retries, 3);
        assert!((d.retry.budget_ratio - 0.3).abs() < f64::EPSILON);
        assert_eq!(d.retry.budget_min_concurrency, 15);
    }

    #[test]
    fn enum_from_str_parsing_and_rejection() {
        assert_eq!(
            "watch".parse::<DiscoveryMode>().unwrap(),
            DiscoveryMode::Watch
        );
        assert_eq!(
            "WATCH".parse::<DiscoveryMode>().unwrap(),
            DiscoveryMode::Watch
        );
        assert_eq!(
            "Poll".parse::<DiscoveryMode>().unwrap(),
            DiscoveryMode::Poll
        );
        let err = "grpc".parse::<DiscoveryMode>().unwrap_err();
        assert!(
            err.contains("discovery_mode") && err.contains("grpc"),
            "{err}"
        );

        assert_eq!(
            "round_robin".parse::<LoadBalancerStrategy>().unwrap(),
            LoadBalancerStrategy::RoundRobin
        );
        assert_eq!(
            "least_connections".parse::<LoadBalancerStrategy>().unwrap(),
            LoadBalancerStrategy::LeastConnections
        );
        assert_eq!(
            "weighted_round_robin"
                .parse::<LoadBalancerStrategy>()
                .unwrap(),
            LoadBalancerStrategy::WeightedRoundRobin
        );
        let err = "random".parse::<LoadBalancerStrategy>().unwrap_err();
        assert!(err.contains("strategy") && err.contains("random"), "{err}");
    }

    // —— 005 TC-7.3：所有非法边界启动期 fail-fast ——

    #[test]
    fn registry_validation_fails_fast_on_out_of_range() {
        let err = load_from("[registry]\npoll_secs = 0").unwrap_err();
        assert!(err.contains("poll_secs=0"), "{err}");

        let err = load_from("[registry]\nwatch_timeout_secs = 0").unwrap_err();
        assert!(err.contains("watch_timeout_secs=0"), "{err}");
        let err = load_from("[registry]\nwatch_timeout_secs = 301").unwrap_err();
        assert!(err.contains("watch_timeout_secs=301"), "{err}");
        assert!(load_from("[registry]\nwatch_timeout_secs = 1").is_ok());
        assert!(load_from("[registry]\nwatch_timeout_secs = 300").is_ok());

        let err = load_from("[registry]\nwatch_backoff_base_ms = 49").unwrap_err();
        assert!(err.contains("watch_backoff_base_ms=49"), "{err}");
        assert!(load_from("[registry]\nwatch_backoff_base_ms = 50").is_ok());

        let err = load_from("[registry]\nwatch_backoff_base_ms = 500\nwatch_backoff_max_ms = 499")
            .unwrap_err();
        assert!(
            err.contains("watch_backoff_max_ms=499") && err.contains("watch_backoff_base_ms=500"),
            "{err}"
        );

        assert!(load_from("[registry]\ndiscovery_mode = \"push\"").is_err());
        assert!(load_from("[load_balancer]\nstrategy = \"random\"").is_err());
    }

    #[test]
    fn protection_rate_limit_validation_fails_fast() {
        let err = load_from(
            "[protection.default.rate_limit]\nenabled = true\nqps = 0\nmax_concurrent = 0",
        )
        .unwrap_err();
        assert!(err.contains("rate_limit"), "{err}");

        // 服务覆写单独开启 enabled=true 但默认 qps/max_concurrent 均为 0 也须拦截
        let err = load_from("[protection.services.pay.rate_limit]\nenabled = true").unwrap_err();
        assert!(
            err.contains("protection.services.pay") && err.contains("rate_limit"),
            "{err}"
        );

        assert!(load_from("[protection.default.rate_limit]\nenabled = true\nqps = 10").is_ok());
        assert!(
            load_from("[protection.default.rate_limit]\nenabled = true\nmax_concurrent = 5")
                .is_ok()
        );
    }

    #[test]
    fn protection_circuit_breaker_validation_fails_fast() {
        let err = load_from("[protection.default.circuit_breaker]\nwindow_secs = 0").unwrap_err();
        assert!(err.contains("window_secs=0"), "{err}");
        let err = load_from("[protection.default.circuit_breaker]\nwindow_secs = 301").unwrap_err();
        assert!(err.contains("window_secs=301"), "{err}");
        assert!(load_from("[protection.default.circuit_breaker]\nwindow_secs = 1").is_ok());
        assert!(load_from("[protection.default.circuit_breaker]\nwindow_secs = 300").is_ok());

        let err = load_from("[protection.default.circuit_breaker]\nmin_requests = 0").unwrap_err();
        assert!(err.contains("min_requests=0"), "{err}");

        let err = load_from("[protection.default.circuit_breaker]\nfailure_rate_threshold = 0.0")
            .unwrap_err();
        assert!(err.contains("failure_rate_threshold=0"), "{err}");
        let err = load_from("[protection.default.circuit_breaker]\nfailure_rate_threshold = 1.5")
            .unwrap_err();
        assert!(err.contains("failure_rate_threshold=1.5"), "{err}");
        assert!(
            load_from("[protection.default.circuit_breaker]\nfailure_rate_threshold = 1.0").is_ok()
        );

        let err =
            load_from("[protection.default.circuit_breaker]\nopen_duration_secs = 0").unwrap_err();
        assert!(err.contains("open_duration_secs=0"), "{err}");

        let err = load_from("[protection.default.circuit_breaker]\nhalf_open_max_probes = 0")
            .unwrap_err();
        assert!(err.contains("half_open_max_probes=0"), "{err}");

        // NaN / Infinity 防护
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.1] {
            let cfg = ProtectionConfig {
                default: ServiceProtectionConfig {
                    circuit_breaker: CircuitBreakerConfig {
                        failure_rate_threshold: bad,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ..Default::default()
            };
            let err = cfg.validate().unwrap_err();
            assert!(err.contains("failure_rate_threshold"), "{err}");
        }
    }

    #[test]
    fn protection_outlier_validation_fails_fast() {
        let err = load_from("[protection.default.outlier_detection]\nconsecutive_failures = 0")
            .unwrap_err();
        assert!(err.contains("consecutive_failures=0"), "{err}");

        let err = load_from("[protection.default.outlier_detection]\nbase_ejection_secs = 0")
            .unwrap_err();
        assert!(err.contains("base_ejection_secs=0"), "{err}");

        let err = load_from(
            "[protection.default.outlier_detection]\nbase_ejection_secs = 60\nmax_ejection_secs = 30",
        )
        .unwrap_err();
        assert!(
            err.contains("max_ejection_secs=30") && err.contains("base_ejection_secs=60"),
            "{err}"
        );

        // 服务覆写抬高 base_ejection_secs 超过 default 的 max_ejection_secs 也须 fail-fast
        let err = load_from("[protection.services.s1.outlier_detection]\nbase_ejection_secs = 400")
            .unwrap_err();
        assert!(
            err.contains("protection.services.s1") && err.contains("max_ejection_secs=300"),
            "{err}"
        );

        let err = load_from("[protection.default.outlier_detection]\nmax_ejection_percent = 101")
            .unwrap_err();
        assert!(err.contains("max_ejection_percent=101"), "{err}");
        assert!(
            load_from("[protection.default.outlier_detection]\nmax_ejection_percent = 0").is_ok()
        );
        assert!(
            load_from("[protection.default.outlier_detection]\nmax_ejection_percent = 100").is_ok()
        );
    }

    #[test]
    fn protection_retry_validation_fails_fast() {
        let err = load_from("[protection.default.retry]\nmax_retries = 6").unwrap_err();
        assert!(err.contains("max_retries=6"), "{err}");
        assert!(load_from("[protection.default.retry]\nmax_retries = 0").is_ok());
        assert!(load_from("[protection.default.retry]\nmax_retries = 5").is_ok());

        let err = load_from("[protection.default.retry]\nretryable_methods = [\"BAD METHOD\"]")
            .unwrap_err();
        assert!(
            err.contains("retryable_methods") && err.contains("BAD METHOD"),
            "{err}"
        );
        let err = load_from("[protection.default.retry]\nretryable_methods = [\"\"]").unwrap_err();
        assert!(err.contains("retryable_methods"), "{err}");

        let err = load_from("[protection.default.retry]\nretryable_statuses = [499]").unwrap_err();
        assert!(
            err.contains("retryable_statuses") && err.contains("499"),
            "{err}"
        );
        let err = load_from("[protection.default.retry]\nretryable_statuses = [600]").unwrap_err();
        assert!(
            err.contains("retryable_statuses") && err.contains("600"),
            "{err}"
        );
        assert!(load_from("[protection.default.retry]\nretryable_statuses = [500, 599]").is_ok());

        let err = load_from("[protection.default.retry]\nbudget_ratio = 0.0").unwrap_err();
        assert!(err.contains("budget_ratio=0"), "{err}");
        let err = load_from("[protection.default.retry]\nbudget_ratio = 1.1").unwrap_err();
        assert!(err.contains("budget_ratio=1.1"), "{err}");
        assert!(load_from("[protection.default.retry]\nbudget_ratio = 1.0").is_ok());

        for bad in [f64::NAN, f64::INFINITY, -0.5] {
            let cfg = ProtectionConfig {
                default: ServiceProtectionConfig {
                    retry: RetryConfig {
                        budget_ratio: bad,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ..Default::default()
            };
            let err = cfg.validate().unwrap_err();
            assert!(err.contains("budget_ratio"), "{err}");
        }
    }

    #[test]
    fn invalid_env_override_values_fail_fast() {
        let mut cfg = Config::default();
        let err = cfg
            .apply_resilience_env_overrides(|k| {
                (k == "VELOX_MESH__LOAD_BALANCER__STRATEGY").then(|| "bogus".to_string())
            })
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("LOAD_BALANCER__STRATEGY") && err.contains("bogus"),
            "{err}"
        );

        let err = cfg
            .apply_resilience_env_overrides(|k| {
                (k == "VELOX_MESH__PROTECTION__DEFAULT__RETRY__ENABLED")
                    .then(|| "not_a_bool".to_string())
            })
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("PROTECTION__DEFAULT__RETRY__ENABLED") && err.contains("not_a_bool"),
            "{err}"
        );
    }

    // —— 008 TC-1.1：[config_center] 默认值、ENV 覆盖与全非法字段 fail-fast ——

    #[test]
    fn config_center_defaults_env_overrides_and_validation() {
        // 默认值锚（enabled=false，零回归）
        let cfg = Config::load(None).unwrap();
        assert!(!cfg.config_center.enabled);
        assert_eq!(cfg.config_center.endpoint, "http://127.0.0.1:8200");
        assert_eq!(cfg.config_center.namespace, "velox-mesh");
        assert_eq!(cfg.config_center.policy_key, "governance");
        assert_eq!(cfg.config_center.watch_timeout_secs, 30);
        assert_eq!(cfg.config_center.watch_backoff_base_ms, 500);
        assert_eq!(cfg.config_center.watch_backoff_max_ms, 8000);

        // ENV 覆盖优先于 TOML
        let mut cfg = load_from(
            r#"
[config_center]
enabled = false
endpoint = "http://127.0.0.1:8200"
namespace = "velox-mesh"
policy_key = "governance"
watch_timeout_secs = 20
watch_backoff_base_ms = 200
watch_backoff_max_ms = 4000
"#,
        )
        .unwrap();
        let env: BTreeMap<&str, &str> = BTreeMap::from([
            ("VELOX_MESH__CONFIG_CENTER__ENABLED", "true"),
            (
                "VELOX_MESH__CONFIG_CENTER__ENDPOINT",
                "http://10.0.0.8:8200",
            ),
            ("VELOX_MESH__CONFIG_CENTER__NAMESPACE", "prod_mesh-01"),
            ("VELOX_MESH__CONFIG_CENTER__POLICY_KEY", "mesh.governance"),
            ("VELOX_MESH__CONFIG_CENTER__WATCH_TIMEOUT_SECS", "60"),
            ("VELOX_MESH__CONFIG_CENTER__WATCH_BACKOFF_BASE_MS", "100"),
            ("VELOX_MESH__CONFIG_CENTER__WATCH_BACKOFF_MAX_MS", "5000"),
        ]);
        cfg.apply_resilience_env_overrides(|k| env.get(k).map(|v| (*v).to_string()))
            .unwrap();
        cfg.config_center.validate().unwrap();
        assert!(cfg.config_center.enabled);
        assert_eq!(cfg.config_center.endpoint, "http://10.0.0.8:8200");
        assert_eq!(cfg.config_center.namespace, "prod_mesh-01");
        assert_eq!(cfg.config_center.policy_key, "mesh.governance");
        assert_eq!(cfg.config_center.watch_timeout_secs, 60);
        assert_eq!(cfg.config_center.watch_backoff_base_ms, 100);
        assert_eq!(cfg.config_center.watch_backoff_max_ms, 5000);

        // ENV 解析非法值 fail-fast
        let mut bad_env_cfg = Config::default();
        let err = bad_env_cfg
            .apply_resilience_env_overrides(|k| {
                (k == "VELOX_MESH__CONFIG_CENTER__ENABLED").then(|| "maybe".to_string())
            })
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("CONFIG_CENTER__ENABLED") && err.contains("maybe"),
            "{err}"
        );
        let err = bad_env_cfg
            .apply_resilience_env_overrides(|k| {
                (k == "VELOX_MESH__CONFIG_CENTER__WATCH_TIMEOUT_SECS").then(|| "abc".to_string())
            })
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("CONFIG_CENTER__WATCH_TIMEOUT_SECS") && err.contains("abc"),
            "{err}"
        );

        // 所有非法字段 fail-fast（即便 enabled = false 也必须拦截）
        let err = load_from("[config_center]\nenabled = false\nendpoint = \"   \"").unwrap_err();
        assert!(err.contains("endpoint"), "{err}");

        let err = load_from("[config_center]\nnamespace = \"\"").unwrap_err();
        assert!(err.contains("namespace"), "{err}");
        let err = load_from("[config_center]\nnamespace = \"velox.mesh\"").unwrap_err();
        assert!(err.contains("namespace"), "{err}");
        let err = load_from("[config_center]\nnamespace = \"velox/mesh\"").unwrap_err();
        assert!(err.contains("namespace"), "{err}");
        assert!(load_from("[config_center]\nnamespace = \"Mesh_01-prod\"").is_ok());

        let err = load_from("[config_center]\npolicy_key = \"\"").unwrap_err();
        assert!(err.contains("policy_key"), "{err}");
        let err = load_from("[config_center]\npolicy_key = \"  \"").unwrap_err();
        assert!(err.contains("policy_key"), "{err}");

        let err = load_from("[config_center]\nwatch_timeout_secs = 0").unwrap_err();
        assert!(err.contains("watch_timeout_secs=0"), "{err}");
        let err = load_from("[config_center]\nwatch_timeout_secs = 301").unwrap_err();
        assert!(err.contains("watch_timeout_secs=301"), "{err}");
        assert!(load_from("[config_center]\nwatch_timeout_secs = 1").is_ok());
        assert!(load_from("[config_center]\nwatch_timeout_secs = 300").is_ok());

        let err = load_from("[config_center]\nwatch_backoff_base_ms = 49").unwrap_err();
        assert!(err.contains("watch_backoff_base_ms=49"), "{err}");
        assert!(load_from("[config_center]\nwatch_backoff_base_ms = 50").is_ok());

        let err =
            load_from("[config_center]\nwatch_backoff_base_ms = 500\nwatch_backoff_max_ms = 499")
                .unwrap_err();
        assert!(
            err.contains("watch_backoff_max_ms=499") && err.contains("watch_backoff_base_ms=500"),
            "{err}"
        );
        assert!(load_from(
            "[config_center]\nwatch_backoff_base_ms = 500\nwatch_backoff_max_ms = 500"
        )
        .is_ok());

        // DynamicGovernancePolicy JSON 解析与校验
        let valid: DynamicGovernancePolicy = serde_json::from_str(
            r#"{
                "load_balancer": { "strategy": "least_connections" },
                "protection": {
                    "default": {
                        "rate_limit": { "enabled": true, "qps": 10, "burst": 20 }
                    }
                }
            }"#,
        )
        .unwrap();
        valid.validate().unwrap();
        assert_eq!(
            valid.load_balancer.unwrap().strategy,
            LoadBalancerStrategy::LeastConnections
        );
        assert!(valid.protection.unwrap().default.rate_limit.enabled);

        let invalid: DynamicGovernancePolicy = serde_json::from_str(
            r#"{
                "protection": {
                    "default": {
                        "circuit_breaker": { "enabled": true, "failure_rate_threshold": 2.0 }
                    }
                }
            }"#,
        )
        .unwrap();
        let err = invalid.validate().unwrap_err();
        assert!(err.contains("failure_rate_threshold"), "{err}");
    }

    // —— 009：控制面与管理面鉴权默认值、脱敏 Debug、ENV 覆盖与 fail-fast ——

    #[test]
    fn auth_defaults_redacted_debug_env_and_fail_fast() {
        // 默认关闭，零回归
        let cfg = Config::load(None).unwrap();
        assert!(!cfg.auth.enabled);
        assert!(cfg.auth.tokens.is_empty());
        assert!(!cfg.auth.protect_reads);
        assert!(cfg.registry.auth_token.is_empty());
        assert!(cfg.config_center.auth_token.is_empty());

        let reg_unset_dbg = format!("{:?}", cfg.registry);
        assert!(
            reg_unset_dbg.contains("auth_token_set: false"),
            "{reg_unset_dbg}"
        );
        let cc_unset_dbg = format!("{:?}", cfg.config_center);
        assert!(
            cc_unset_dbg.contains("auth_token_set: false"),
            "{cc_unset_dbg}"
        );

        // auth.enabled=true 但无 Token 时启动期 fail-fast
        let err = load_from("[auth]\nenabled = true\n").unwrap_err();
        assert!(err.contains("auth"), "{err}");

        // 合法 TOML + ENV 覆盖 + 凭据脱敏 Debug（严禁包含任何 Token 原文）
        let mut cfg = load_from(
            r#"
[auth]
enabled = true
tokens = ["toml-admin-secret-001"]

[registry]
auth_token = "toml-reg-secret-002"

[config_center]
auth_token = "toml-cfg-secret-003"
"#,
        )
        .unwrap();
        let dbg_toml = format!("{cfg:?}");
        assert!(dbg_toml.contains("auth_token_set: true"), "{dbg_toml}");
        assert!(!dbg_toml.contains("toml-admin-secret-001"), "{dbg_toml}");
        assert!(!dbg_toml.contains("toml-reg-secret-002"), "{dbg_toml}");
        assert!(!dbg_toml.contains("toml-cfg-secret-003"), "{dbg_toml}");

        let env: BTreeMap<&str, &str> = BTreeMap::from([
            ("VELOX_MESH__REGISTRY__AUTH_TOKEN", "env-reg-secret-999"),
            (
                "VELOX_MESH__CONFIG_CENTER__AUTH_TOKEN",
                "env-cfg-secret-888",
            ),
            ("VELOX_MESH__AUTH__ENABLED", "true"),
            ("VELOX_MESH__AUTH__TOKENS", "env-adm-1, env-adm-2"),
            ("VELOX_MESH__AUTH__PROTECT_READS", "true"),
        ]);
        cfg.apply_resilience_env_overrides(|k| env.get(k).map(|v| (*v).to_string()))
            .unwrap();
        cfg.auth.validate().unwrap();
        assert!(cfg.auth.enabled);
        assert!(cfg.auth.protect_reads);
        assert_eq!(cfg.auth.tokens, vec!["env-adm-1", "env-adm-2"]);
        assert_eq!(cfg.registry.auth_token, "env-reg-secret-999");
        assert_eq!(cfg.config_center.auth_token, "env-cfg-secret-888");

        let reg_dbg = format!("{:?}", cfg.registry);
        assert!(reg_dbg.contains("auth_token_set: true"), "{reg_dbg}");
        assert!(!reg_dbg.contains("env-reg-secret-999"), "{reg_dbg}");

        let cc_dbg = format!("{:?}", cfg.config_center);
        assert!(cc_dbg.contains("auth_token_set: true"), "{cc_dbg}");
        assert!(!cc_dbg.contains("env-cfg-secret-888"), "{cc_dbg}");
    }

    // —— 010：同区优先（preferred_zone）与声明式元数据灰度路由（routing）默认值、ENV 与 fail-fast ——

    #[test]
    fn routing_and_preferred_zone_defaults_env_and_validation() {
        // 默认值锚：preferred_zone 空、routing.services 空、ServiceRoutingConfig 默认 fallback_to_any=true
        let cfg = Config::load(None).unwrap();
        assert!(cfg.load_balancer.preferred_zone.is_empty());
        assert!(cfg.routing.services.is_empty());
        let default_svc_routing = ServiceRoutingConfig::default();
        assert!(default_svc_routing.fallback_to_any);
        assert!(default_svc_routing.rules.is_empty());

        // TOML 加载 + ENV 覆盖 preferred_zone
        let mut cfg = load_from(
            r#"
[load_balancer]
preferred_zone = "az-a"

[routing.services.orders]
fallback_to_any = false

[[routing.services.orders.rules]]
header = "x-canary"
value = "true"
match_labels = { version = "v2", env = "canary" }
"#,
        )
        .unwrap();
        assert_eq!(cfg.load_balancer.preferred_zone, "az-a");
        let orders = cfg.routing.services.get("orders").unwrap();
        assert!(!orders.fallback_to_any);
        assert_eq!(orders.rules.len(), 1);
        assert_eq!(orders.rules[0].header, "x-canary");
        assert_eq!(orders.rules[0].value, "true");
        assert_eq!(
            orders.rules[0]
                .match_labels
                .get("version")
                .map(String::as_str),
            Some("v2")
        );

        let env: BTreeMap<&str, &str> =
            BTreeMap::from([("VELOX_MESH__LOAD_BALANCER__PREFERRED_ZONE", "az-b")]);
        cfg.apply_resilience_env_overrides(|k| env.get(k).map(|v| (*v).to_string()))
            .unwrap();
        assert_eq!(cfg.load_balancer.preferred_zone, "az-b");

        // RoutingConfig::validate fail-fast：空 header / 空 value / 空 match_labels / 空键 / 空值
        let err = load_from(
            r#"
[[routing.services.svc.rules]]
header = "  "
value = "true"
match_labels = { version = "v2" }
"#,
        )
        .unwrap_err();
        assert!(err.contains("header"), "{err}");

        let err = load_from(
            r#"
[[routing.services.svc.rules]]
header = "x-canary"
value = ""
match_labels = { version = "v2" }
"#,
        )
        .unwrap_err();
        assert!(err.contains("value"), "{err}");

        let err = load_from(
            r#"
[[routing.services.svc.rules]]
header = "x-canary"
value = "true"
match_labels = {}
"#,
        )
        .unwrap_err();
        assert!(err.contains("match_labels"), "{err}");

        let bad_key_cfg = RoutingConfig {
            services: BTreeMap::from([(
                "svc".to_string(),
                ServiceRoutingConfig {
                    fallback_to_any: true,
                    rules: vec![HeaderRouteRule {
                        header: "x-canary".to_string(),
                        value: "true".to_string(),
                        match_labels: BTreeMap::from([(" ".to_string(), "v2".to_string())]),
                    }],
                },
            )]),
        };
        assert!(bad_key_cfg.validate().unwrap_err().contains("空键名"));

        let err = load_from(
            r#"
[[routing.services.svc.rules]]
header = "x-canary"
value = "true"
match_labels = { version = "  " }
"#,
        )
        .unwrap_err();
        assert!(err.contains("version"), "{err}");

        // DynamicGovernancePolicy 扩展 routing 校验
        let valid_dyn: DynamicGovernancePolicy = serde_json::from_str(
            r#"{
                "load_balancer": { "preferred_zone": "az-c" },
                "routing": {
                    "services": {
                        "demo": {
                            "fallback_to_any": false,
                            "rules": [
                                { "header": "x-canary", "value": "true", "match_labels": { "version": "v2" } }
                            ]
                        }
                    }
                }
            }"#,
        )
        .unwrap();
        valid_dyn.validate().unwrap();
        assert_eq!(valid_dyn.load_balancer.unwrap().preferred_zone, "az-c");
        assert!(!valid_dyn.routing.unwrap().services["demo"].fallback_to_any);

        let invalid_dyn: DynamicGovernancePolicy = serde_json::from_str(
            r#"{
                "routing": {
                    "services": {
                        "demo": {
                            "rules": [
                                { "header": "x-canary", "value": "true", "match_labels": {} }
                            ]
                        }
                    }
                }
            }"#,
        )
        .unwrap();
        assert!(invalid_dyn.validate().unwrap_err().contains("match_labels"));
    }
}
