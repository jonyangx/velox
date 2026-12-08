//! 服务级熔断器：三态状态机（Closed / Open / HalfOpen）+ 按秒环形滑动窗口。
//!
//! - 统计窗口为定长环形数组（最多 300 桶），O(1) 写、零后台清理任务；
//! - `HalfOpen` 探针受 [`CbPermit`] RAII 保护：若请求被客户端提前取消导致未调用
//!   `record_outcome`，`Drop` 自动回收探针槽位，防止永久卡死 `HalfOpen`（TC-2.4）；
//! - 失败归因：连接错 / 超时 / `5xx` 计失败；`2xx/3xx/4xx` 计成功；本地限流 `429` 不计入。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::config::CircuitBreakerConfig;
use crate::protection::Clock;

/// 熔断器拒绝信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CircuitOpenInfo {
    pub remaining_secs: u64,
}

/// 单次请求完成结果（供熔断器记账）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CbOutcome {
    Success,
    Failure,
}

/// 管理面熔断状态快照（snake_case JSON）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct CircuitBreakerView {
    pub enabled: bool,
    pub state: &'static str,
    pub window_requests: u64,
    pub window_failures: u64,
    pub failure_rate: f64,
    pub open_remaining_secs: u64,
    pub rejected_total: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct Bucket {
    epoch_sec: u64,
    total: u64,
    failures: u64,
}

struct RingWindow {
    origin: Instant,
    window_secs: u64,
    buckets: Vec<Bucket>,
}

impl RingWindow {
    fn new(origin: Instant, window_secs: u64) -> Self {
        Self {
            origin,
            window_secs: window_secs.max(1),
            buckets: vec![Bucket::default(); window_secs.max(1) as usize],
        }
    }

    fn epoch_sec(&self, now: Instant) -> u64 {
        // +1 避免默认 bucket.epoch_sec == 0 与 t=0 混淆
        now.saturating_duration_since(self.origin).as_secs() + 1
    }

    fn record(&mut self, now: Instant, is_failure: bool) {
        let sec = self.epoch_sec(now);
        let idx = (sec as usize) % self.buckets.len();
        let b = &mut self.buckets[idx];
        if b.epoch_sec != sec {
            b.epoch_sec = sec;
            b.total = 0;
            b.failures = 0;
        }
        b.total += 1;
        if is_failure {
            b.failures += 1;
        }
    }

    fn summary(&self, now: Instant) -> (u64, u64) {
        let cur = self.epoch_sec(now);
        let mut total = 0u64;
        let mut failures = 0u64;
        for b in &self.buckets {
            if b.epoch_sec > 0 && cur.saturating_sub(b.epoch_sec) < self.window_secs {
                total += b.total;
                failures += b.failures;
            }
        }
        (total, failures)
    }

    fn clear(&mut self) {
        for b in &mut self.buckets {
            *b = Bucket::default();
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum InnerState {
    Closed,
    Open {
        opened_at: Instant,
    },
    HalfOpen {
        in_flight_probes: u32,
        succeeded_probes: u32,
    },
}

struct CbInner {
    state: InnerState,
    window: RingWindow,
}

/// 熔断器放行凭据（RAII）：确保 `HalfOpen` 探针在客户端取消时不泄漏槽位。
pub struct CbPermit {
    breaker: Option<Arc<CircuitBreaker>>,
    is_probe: bool,
    completed: bool,
}

impl CbPermit {
    /// 空凭据（熔断器未启用时）。
    pub fn noop() -> Self {
        Self {
            breaker: None,
            is_probe: false,
            completed: true,
        }
    }

    /// 显式上报最终结果（消费 self，确保单次请求至多上报一次）。
    pub fn record_outcome(mut self, outcome: CbOutcome) {
        self.completed = true;
        if let Some(breaker) = self.breaker.take() {
            breaker.finish(self.is_probe, outcome);
        }
    }

    /// 请求在触达上游前退出（例如 `NoInstance`），不计入成败，但须回收探针槽位。
    pub fn cancel(mut self) {
        self.completed = true;
        if self.is_probe {
            if let Some(breaker) = self.breaker.take() {
                breaker.release_aborted_probe();
            }
        }
    }
}

impl Drop for CbPermit {
    fn drop(&mut self) {
        if !self.completed && self.is_probe {
            if let Some(breaker) = self.breaker.take() {
                breaker.release_aborted_probe();
            }
        }
    }
}

/// 单服务熔断器。
pub struct CircuitBreaker {
    service: String,
    min_requests: u64,
    failure_rate_threshold: f64,
    open_duration: Duration,
    half_open_max_probes: u32,
    clock: Arc<dyn Clock>,
    inner: Mutex<CbInner>,
    rejected_total: AtomicU64,
}

impl CircuitBreaker {
    pub fn new(service: String, cfg: &CircuitBreakerConfig, clock: Arc<dyn Clock>) -> Arc<Self> {
        let now = clock.now();
        Arc::new(Self {
            service,
            min_requests: cfg.min_requests,
            failure_rate_threshold: cfg.failure_rate_threshold,
            open_duration: Duration::from_secs(cfg.open_duration_secs),
            half_open_max_probes: cfg.half_open_max_probes,
            clock,
            inner: Mutex::new(CbInner {
                state: InnerState::Closed,
                window: RingWindow::new(now, cfg.window_secs),
            }),
            rejected_total: AtomicU64::new(0),
        })
    }

    /// 请求前准入检查。
    pub fn before_request(self: &Arc<Self>) -> Result<CbPermit, CircuitOpenInfo> {
        let now = self.clock.now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match g.state {
            InnerState::Closed => Ok(CbPermit {
                breaker: Some(Arc::clone(self)),
                is_probe: false,
                completed: false,
            }),
            InnerState::Open { opened_at } => {
                let elapsed = now.saturating_duration_since(opened_at);
                if elapsed >= self.open_duration {
                    g.state = InnerState::HalfOpen {
                        in_flight_probes: 1,
                        succeeded_probes: 0,
                    };
                    drop(g);
                    tracing::warn!(
                        service = %self.service,
                        "circuit breaker transitioned open -> half_open"
                    );
                    Ok(CbPermit {
                        breaker: Some(Arc::clone(self)),
                        is_probe: true,
                        completed: false,
                    })
                } else {
                    let remaining_secs =
                        self.open_duration.saturating_sub(elapsed).as_secs().max(1);
                    drop(g);
                    self.rejected_total.fetch_add(1, Ordering::Relaxed);
                    Err(CircuitOpenInfo { remaining_secs })
                }
            }
            InnerState::HalfOpen {
                in_flight_probes,
                succeeded_probes,
            } => {
                if in_flight_probes.saturating_add(succeeded_probes) < self.half_open_max_probes {
                    g.state = InnerState::HalfOpen {
                        in_flight_probes: in_flight_probes + 1,
                        succeeded_probes,
                    };
                    Ok(CbPermit {
                        breaker: Some(Arc::clone(self)),
                        is_probe: true,
                        completed: false,
                    })
                } else {
                    drop(g);
                    self.rejected_total.fetch_add(1, Ordering::Relaxed);
                    Err(CircuitOpenInfo { remaining_secs: 0 })
                }
            }
        }
    }

    fn finish(&self, is_probe: bool, outcome: CbOutcome) {
        let now = self.clock.now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match g.state {
            InnerState::Closed => {
                g.window.record(now, outcome == CbOutcome::Failure);
                let (total, failures) = g.window.summary(now);
                if total >= self.min_requests {
                    let rate = failures as f64 / total as f64;
                    if rate >= self.failure_rate_threshold {
                        g.state = InnerState::Open { opened_at: now };
                        drop(g);
                        tracing::warn!(
                            service = %self.service,
                            window_requests = total,
                            window_failures = failures,
                            failure_rate = rate,
                            "circuit breaker opened"
                        );
                    }
                }
            }
            InnerState::HalfOpen {
                in_flight_probes,
                succeeded_probes,
            } if is_probe => {
                let next_inflight = in_flight_probes.saturating_sub(1);
                match outcome {
                    CbOutcome::Success => {
                        let next_succeeded = succeeded_probes + 1;
                        if next_succeeded >= self.half_open_max_probes {
                            g.state = InnerState::Closed;
                            g.window.clear();
                            drop(g);
                            tracing::info!(
                                service = %self.service,
                                "circuit breaker recovered half_open -> closed"
                            );
                        } else {
                            g.state = InnerState::HalfOpen {
                                in_flight_probes: next_inflight,
                                succeeded_probes: next_succeeded,
                            };
                        }
                    }
                    CbOutcome::Failure => {
                        g.state = InnerState::Open { opened_at: now };
                        drop(g);
                        tracing::warn!(
                            service = %self.service,
                            "circuit breaker probe failed, half_open -> open"
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn release_aborted_probe(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let InnerState::HalfOpen {
            in_flight_probes,
            succeeded_probes,
        } = g.state
        {
            g.state = InnerState::HalfOpen {
                in_flight_probes: in_flight_probes.saturating_sub(1),
                succeeded_probes,
            };
        }
    }

    /// 人工复位逃生门：强制回到 `Closed` 并清空窗口。
    pub fn reset(&self) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let was_non_closed = !matches!(g.state, InnerState::Closed);
        g.state = InnerState::Closed;
        g.window.clear();
        was_non_closed
    }

    pub fn view(&self) -> CircuitBreakerView {
        let now = self.clock.now();
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (window_requests, window_failures) = g.window.summary(now);
        let failure_rate = if window_requests > 0 {
            window_failures as f64 / window_requests as f64
        } else {
            0.0
        };
        let (state, open_remaining_secs) = match g.state {
            InnerState::Closed => ("closed", 0),
            InnerState::Open { opened_at } => {
                let elapsed = now.saturating_duration_since(opened_at);
                if elapsed >= self.open_duration {
                    ("half_open", 0)
                } else {
                    ("open", self.open_duration.saturating_sub(elapsed).as_secs())
                }
            }
            InnerState::HalfOpen { .. } => ("half_open", 0),
        };
        CircuitBreakerView {
            enabled: true,
            state,
            window_requests,
            window_failures,
            failure_rate,
            open_remaining_secs,
            rejected_total: self.rejected_total.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protection::MockClock;

    fn make_cb(clock: Arc<MockClock>) -> Arc<CircuitBreaker> {
        CircuitBreaker::new(
            "svc".to_string(),
            &CircuitBreakerConfig {
                enabled: true,
                window_secs: 30,
                min_requests: 10,
                failure_rate_threshold: 0.5,
                open_duration_secs: 30,
                half_open_max_probes: 2,
            },
            clock,
        )
    }

    #[test]
    fn three_state_closed_open_half_open_closed_lifecycle() {
        let clock = Arc::new(MockClock::new());
        let cb = make_cb(clock.clone());

        // 5 成功 + 5 失败 → 触发 Open
        for _ in 0..5 {
            cb.before_request()
                .unwrap()
                .record_outcome(CbOutcome::Success);
        }
        for _ in 0..5 {
            cb.before_request()
                .unwrap()
                .record_outcome(CbOutcome::Failure);
        }
        assert_eq!(cb.view().state, "open");
        assert!(cb.before_request().is_err());

        // 冷却 30s → HalfOpen，最多放行 2 个并发探针
        clock.advance(Duration::from_secs(30));
        let p1 = cb.before_request().expect("probe 1 allowed");
        let p2 = cb.before_request().expect("probe 2 allowed");
        assert!(cb.before_request().is_err(), "probe 3 must be rejected");
        assert_eq!(cb.view().state, "half_open");

        p1.record_outcome(CbOutcome::Success);
        assert_eq!(cb.view().state, "half_open");
        p2.record_outcome(CbOutcome::Success);
        assert_eq!(cb.view().state, "closed");
        assert_eq!(cb.view().window_requests, 0);
    }

    #[test]
    fn half_open_probe_failure_reopens_immediately() {
        let clock = Arc::new(MockClock::new());
        let cb = make_cb(clock.clone());
        for _ in 0..10 {
            cb.before_request()
                .unwrap()
                .record_outcome(CbOutcome::Failure);
        }
        clock.advance(Duration::from_secs(30));
        let p1 = cb.before_request().unwrap();
        let p2 = cb.before_request().unwrap();
        p1.record_outcome(CbOutcome::Success);
        p2.record_outcome(CbOutcome::Failure);
        assert_eq!(cb.view().state, "open");
        assert!(cb.before_request().is_err());
    }

    #[test]
    fn aborted_half_open_probe_does_not_leak_slot() {
        let clock = Arc::new(MockClock::new());
        let cb = CircuitBreaker::new(
            "svc".to_string(),
            &CircuitBreakerConfig {
                enabled: true,
                window_secs: 30,
                min_requests: 2,
                failure_rate_threshold: 0.5,
                open_duration_secs: 10,
                half_open_max_probes: 1,
            },
            clock.clone(),
        );
        cb.before_request()
            .unwrap()
            .record_outcome(CbOutcome::Failure);
        cb.before_request()
            .unwrap()
            .record_outcome(CbOutcome::Failure);
        clock.advance(Duration::from_secs(10));

        // 模拟客户端取消：拿到 probe 后直接 drop 不记结果
        let probe = cb.before_request().unwrap();
        assert!(cb.before_request().is_err());
        drop(probe);

        // 槽位自动归还，新请求可继续探测并恢复
        let probe2 = cb.before_request().expect("probe slot should be reclaimed");
        probe2.record_outcome(CbOutcome::Success);
        assert_eq!(cb.view().state, "closed");
    }

    #[test]
    fn sliding_window_expires_old_failures() {
        let clock = Arc::new(MockClock::new());
        let cb = CircuitBreaker::new(
            "svc".to_string(),
            &CircuitBreakerConfig {
                enabled: true,
                window_secs: 10,
                min_requests: 4,
                failure_rate_threshold: 0.5,
                open_duration_secs: 30,
                half_open_max_probes: 1,
            },
            clock.clone(),
        );
        for _ in 0..3 {
            cb.before_request()
                .unwrap()
                .record_outcome(CbOutcome::Failure);
        }
        clock.advance(Duration::from_secs(11));
        for _ in 0..2 {
            cb.before_request()
                .unwrap()
                .record_outcome(CbOutcome::Success);
        }
        let view = cb.view();
        assert_eq!(view.state, "closed");
        assert_eq!(view.window_requests, 2);
        assert_eq!(view.window_failures, 0);
    }
}
