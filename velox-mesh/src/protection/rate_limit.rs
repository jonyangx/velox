//! 服务级限流：令牌桶（QPS）+ 信号量（最大在途并发）。
//!
//! - 仅进程内内存状态，无跨宿主机同步（ADR 0008 D2）；
//! - 令牌桶按单调时钟平滑补充，持锁时间极短且不跨 `.await`；
//! - 最大并发经 `tokio::sync::Semaphore` 的 `OwnedSemaphorePermit` 发放，
//!   随 [`RateLimitLease`] 绑定至响应流结束或客户端断开时自动归还（RAII）。

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::config::RateLimitConfig;
use crate::protection::Clock;

/// 限流拒绝信息（用于生成 429 `rate_limited` + `Retry-After` 响应头）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitRejected {
    pub retry_after_secs: u64,
}

/// 并发在途租约（RAII）：Drop 时自动归还并发信号量许可并递减 `inflight` 计数。
#[derive(Debug)]
pub struct RateLimitLease {
    #[allow(dead_code)]
    permit: Option<OwnedSemaphorePermit>,
    inflight: Option<Arc<AtomicUsize>>,
}

impl RateLimitLease {
    /// 空租约（限流未启用或仅启用 QPS 限流时）。
    pub fn noop() -> Self {
        Self {
            permit: None,
            inflight: None,
        }
    }
}

impl Drop for RateLimitLease {
    fn drop(&mut self) {
        if let Some(counter) = &self.inflight {
            counter.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// 管理面限流状态快照（snake_case JSON 视图）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct RateLimitView {
    pub enabled: bool,
    pub qps: u32,
    pub burst: u32,
    pub max_concurrent: usize,
    pub inflight: usize,
    pub rejected_total: u64,
}

struct TokenBucketState {
    tokens: f64,
    last_refill: Instant,
}

/// 单服务限流器。
pub struct ServiceRateLimiter {
    qps: u32,
    burst: u32,
    max_concurrent: usize,
    clock: Arc<dyn Clock>,
    bucket: Option<Mutex<TokenBucketState>>,
    semaphore: Option<Arc<Semaphore>>,
    inflight: Arc<AtomicUsize>,
    rejected_total: AtomicU64,
}

impl ServiceRateLimiter {
    pub fn new(cfg: &RateLimitConfig, clock: Arc<dyn Clock>) -> Self {
        let burst = if cfg.burst == 0 {
            cfg.qps.max(1)
        } else {
            cfg.burst
        };
        let now = clock.now();
        let bucket = if cfg.qps > 0 {
            Some(Mutex::new(TokenBucketState {
                tokens: burst as f64,
                last_refill: now,
            }))
        } else {
            None
        };
        let semaphore = if cfg.max_concurrent > 0 {
            Some(Arc::new(Semaphore::new(cfg.max_concurrent)))
        } else {
            None
        };
        Self {
            qps: cfg.qps,
            burst,
            max_concurrent: cfg.max_concurrent,
            clock,
            bucket,
            semaphore,
            inflight: Arc::new(AtomicUsize::new(0)),
            rejected_total: AtomicU64::new(0),
        }
    }

    /// 尝试获取本次请求的限流放行资格。
    ///
    /// 注意：并发许可先取，若后续 QPS 令牌桶判定不足，必须在返回前立即释放
    /// `permit`（通过直接 drop），严禁在失败路径泄漏并发名额（TC-1.5）。
    pub fn try_acquire(&self) -> Result<RateLimitLease, RateLimitRejected> {
        let permit = if let Some(sem) = &self.semaphore {
            match Arc::clone(sem).try_acquire_owned() {
                Ok(p) => Some(p),
                Err(_) => {
                    self.rejected_total.fetch_add(1, Ordering::Relaxed);
                    return Err(RateLimitRejected {
                        retry_after_secs: 1,
                    });
                }
            }
        } else {
            None
        };

        if let Some(bucket) = &self.bucket {
            let now = self.clock.now();
            let mut state = bucket.lock().unwrap_or_else(|e| e.into_inner());
            let elapsed = now
                .saturating_duration_since(state.last_refill)
                .as_secs_f64();
            if elapsed > 0.0 {
                state.tokens = (state.tokens + elapsed * self.qps as f64).min(self.burst as f64);
                state.last_refill = now;
            }
            if state.tokens >= 1.0 {
                state.tokens -= 1.0;
            } else {
                let missing = 1.0 - state.tokens;
                let wait_secs = (missing / self.qps as f64).ceil().max(1.0) as u64;
                drop(state);
                // 显式释放先前获取的并发许可，防泄漏
                drop(permit);
                self.rejected_total.fetch_add(1, Ordering::Relaxed);
                return Err(RateLimitRejected {
                    retry_after_secs: wait_secs,
                });
            }
        }

        let inflight = if permit.is_some() {
            self.inflight.fetch_add(1, Ordering::SeqCst);
            Some(Arc::clone(&self.inflight))
        } else {
            None
        };
        Ok(RateLimitLease { permit, inflight })
    }

    pub fn view(&self) -> RateLimitView {
        RateLimitView {
            enabled: true,
            qps: self.qps,
            burst: self.burst,
            max_concurrent: self.max_concurrent,
            inflight: self.inflight.load(Ordering::SeqCst),
            rejected_total: self.rejected_total.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::protection::MockClock;

    #[test]
    fn token_bucket_enforces_burst_and_refills_precisely() {
        let clock = Arc::new(MockClock::new());
        let limiter = ServiceRateLimiter::new(
            &RateLimitConfig {
                enabled: true,
                qps: 10,
                burst: 10,
                max_concurrent: 0,
            },
            clock.clone(),
        );
        for _ in 0..10 {
            assert!(limiter.try_acquire().is_ok());
        }
        let rej = limiter.try_acquire().unwrap_err();
        assert!(rej.retry_after_secs >= 1);
        assert!(limiter.try_acquire().is_err());

        // 推进 500ms 精确补充 5 个令牌
        clock.advance(Duration::from_millis(500));
        for _ in 0..5 {
            assert!(limiter.try_acquire().is_ok());
        }
        assert!(limiter.try_acquire().is_err());
        assert_eq!(limiter.view().rejected_total, 3);
    }

    #[test]
    fn qps_rejection_does_not_leak_concurrency_permit() {
        let clock = Arc::new(MockClock::new());
        let limiter = ServiceRateLimiter::new(
            &RateLimitConfig {
                enabled: true,
                qps: 1,
                burst: 1,
                max_concurrent: 1,
            },
            clock.clone(),
        );
        // 第 1 次拿满并立即归还
        let lease1 = limiter.try_acquire().expect("first request allowed");
        assert_eq!(limiter.view().inflight, 1);
        drop(lease1);
        assert_eq!(limiter.view().inflight, 0);

        // 同刻第 2 次被 QPS 拒绝，不得泄漏并发许可
        assert!(limiter.try_acquire().is_err());
        assert_eq!(limiter.view().inflight, 0);

        // 推进 1s 后令牌恢复，并发许可仍可用
        clock.advance(Duration::from_secs(1));
        let lease3 = limiter.try_acquire().expect("should succeed after refill");
        assert_eq!(limiter.view().inflight, 1);
        drop(lease3);
        assert_eq!(limiter.view().inflight, 0);
    }

    #[test]
    fn concurrency_limit_releases_on_lease_drop() {
        let clock = Arc::new(MockClock::new());
        let limiter = ServiceRateLimiter::new(
            &RateLimitConfig {
                enabled: true,
                qps: 0,
                burst: 0,
                max_concurrent: 2,
            },
            clock,
        );
        let l1 = limiter.try_acquire().unwrap();
        let l2 = limiter.try_acquire().unwrap();
        assert_eq!(limiter.view().inflight, 2);
        assert!(limiter.try_acquire().is_err());

        drop(l1);
        assert_eq!(limiter.view().inflight, 1);
        let l3 = limiter.try_acquire().unwrap();
        assert_eq!(limiter.view().inflight, 2);
        drop(l2);
        drop(l3);
        assert_eq!(limiter.view().inflight, 0);
    }
}
