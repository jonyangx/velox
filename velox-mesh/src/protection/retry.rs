//! 安全重试与滑动窗口重试预算（Safe Retry + Retry Budget）。
//!
//! - 仅允许幂等方法 + 非流式请求 + 连接/可重放状态码在剩余总超时预算内换实例重试；
//! - 10s 定长环形窗口跟踪总请求与重试次数，受 `budget_ratio` 与 `budget_min_concurrency`
//!   双重约束，防止下游故障时重试风暴。

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::Method;

use crate::config::RetryConfig;
use crate::protection::Clock;
use crate::proxy::RequestClass;

const RETRY_BUDGET_WINDOW_SECS: usize = 10;

/// 管理面重试统计视图（snake_case JSON）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct RetryView {
    pub enabled: bool,
    pub retries_total: u64,
    pub budget_exhausted_total: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct BudgetBucket {
    epoch_sec: u64,
    requests: u64,
    retries: u64,
}

struct BudgetWindow {
    origin: Instant,
    buckets: [BudgetBucket; RETRY_BUDGET_WINDOW_SECS],
}

impl BudgetWindow {
    fn new(origin: Instant) -> Self {
        Self {
            origin,
            buckets: [BudgetBucket::default(); RETRY_BUDGET_WINDOW_SECS],
        }
    }

    fn epoch_sec(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.origin).as_secs() + 1
    }

    fn bucket_mut(&mut self, now: Instant) -> &mut BudgetBucket {
        let sec = self.epoch_sec(now);
        let idx = (sec as usize) % RETRY_BUDGET_WINDOW_SECS;
        let b = &mut self.buckets[idx];
        if b.epoch_sec != sec {
            b.epoch_sec = sec;
            b.requests = 0;
            b.retries = 0;
        }
        b
    }

    fn record_request(&mut self, now: Instant) {
        self.bucket_mut(now).requests += 1;
    }

    fn record_retry(&mut self, now: Instant) {
        self.bucket_mut(now).retries += 1;
    }

    fn summary(&self, now: Instant) -> (u64, u64) {
        let cur = self.epoch_sec(now);
        let mut reqs = 0u64;
        let mut retries = 0u64;
        for b in &self.buckets {
            if b.epoch_sec > 0 && cur.saturating_sub(b.epoch_sec) < RETRY_BUDGET_WINDOW_SECS as u64
            {
                reqs += b.requests;
                retries += b.retries;
            }
        }
        (reqs, retries)
    }
}

/// 单服务重试策略与预算跟踪器。
pub struct RetryPolicy {
    max_retries: u32,
    retryable_methods: HashSet<Method>,
    retryable_statuses: HashSet<u16>,
    budget_ratio: f64,
    budget_min_concurrency: u32,
    clock: Arc<dyn Clock>,
    window: Mutex<BudgetWindow>,
    retries_total: AtomicU64,
    budget_exhausted_total: AtomicU64,
}

impl RetryPolicy {
    pub fn new(cfg: &RetryConfig, clock: Arc<dyn Clock>) -> Self {
        let retryable_methods = cfg
            .retryable_methods
            .iter()
            .filter_map(|m| m.parse::<Method>().ok())
            .collect();
        let retryable_statuses = cfg.retryable_statuses.iter().copied().collect();
        let now = clock.now();
        Self {
            max_retries: cfg.max_retries,
            retryable_methods,
            retryable_statuses,
            budget_ratio: cfg.budget_ratio,
            budget_min_concurrency: cfg.budget_min_concurrency,
            clock,
            window: Mutex::new(BudgetWindow::new(now)),
            retries_total: AtomicU64::new(0),
            budget_exhausted_total: AtomicU64::new(0),
        }
    }

    pub fn max_retries(&self) -> u32 {
        self.max_retries
    }

    /// 每次进入转发管线记录一次逻辑请求（预算分母）。
    pub fn record_request(&self) {
        let now = self.clock.now();
        self.window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_request(now);
    }

    /// 判断是否允许对某 HTTP 状态码发起重试。
    pub fn is_retryable_status(&self, status_code: u16) -> bool {
        self.retryable_statuses.contains(&status_code)
    }

    /// 检查安全前置条件（不含预算消耗）。
    pub fn is_eligible(
        &self,
        class: RequestClass,
        method: &Method,
        attempt: u32,
        remaining_timeout: Duration,
    ) -> bool {
        class == RequestClass::Normal
            && attempt < self.max_retries
            && !remaining_timeout.is_zero()
            && self.retryable_methods.contains(method)
    }

    /// 在满足前置条件后尝试扣减一次重试预算；返回 `true` 表示放行重试。
    pub fn try_consume_budget(&self) -> bool {
        let now = self.clock.now();
        let mut g = self.window.lock().unwrap_or_else(|e| e.into_inner());
        let (total_reqs, window_retries) = g.summary(now);
        let ratio_cap = ((total_reqs as f64) * self.budget_ratio).ceil() as u64;
        let cap = ratio_cap.max(self.budget_min_concurrency as u64);
        if window_retries < cap {
            g.record_retry(now);
            drop(g);
            self.retries_total.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            drop(g);
            self.budget_exhausted_total.fetch_add(1, Ordering::Relaxed);
            false
        }
    }

    pub fn view(&self) -> RetryView {
        RetryView {
            enabled: true,
            retries_total: self.retries_total.load(Ordering::Relaxed),
            budget_exhausted_total: self.budget_exhausted_total.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protection::MockClock;

    #[test]
    fn retry_budget_stops_storm_at_cap() {
        let clock = Arc::new(MockClock::new());
        let policy = RetryPolicy::new(
            &RetryConfig {
                enabled: true,
                max_retries: 1,
                retryable_methods: vec!["GET".to_string()],
                retryable_statuses: vec![502, 503, 504],
                budget_ratio: 0.2,
                budget_min_concurrency: 2,
            },
            clock,
        );

        let mut allowed = 0;
        for _ in 0..10 {
            policy.record_request();
            if policy.try_consume_budget() {
                allowed += 1;
            }
        }
        // max(ceil(10 * 0.2), 2) == 2
        assert_eq!(allowed, 2);
        let view = policy.view();
        assert_eq!(view.retries_total, 2);
        assert_eq!(view.budget_exhausted_total, 8);
    }

    #[test]
    fn streaming_and_post_are_ineligible() {
        let clock = Arc::new(MockClock::new());
        let policy = RetryPolicy::new(
            &RetryConfig {
                enabled: true,
                max_retries: 2,
                retryable_methods: vec!["GET".to_string(), "HEAD".to_string()],
                retryable_statuses: vec![503],
                budget_ratio: 0.5,
                budget_min_concurrency: 10,
            },
            clock,
        );
        assert!(policy.is_eligible(
            RequestClass::Normal,
            &Method::GET,
            0,
            Duration::from_secs(5)
        ));
        assert!(!policy.is_eligible(
            RequestClass::Streaming,
            &Method::GET,
            0,
            Duration::from_secs(5)
        ));
        assert!(!policy.is_eligible(
            RequestClass::Normal,
            &Method::POST,
            0,
            Duration::from_secs(5)
        ));
        assert!(!policy.is_eligible(RequestClass::Normal, &Method::GET, 0, Duration::ZERO));
    }
}
