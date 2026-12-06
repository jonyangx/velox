//! 退避策略（FR-7 / 语义规格 §2.3）：指数退避 + full jitter，纯函数可测。
//!
//! `delay_n = min(max_delay_ms, base_delay_ms × 2^(n-1))`；
//! full jitter 取 `[delay/2, delay]` 均匀随机；`jitter=off` 供时序断言测试。

use std::time::{SystemTime, UNIX_EPOCH};

/// 重试策略（语义规格 §2.2 设置表）。
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// 最大尝试次数（含首次；1 = 不重试）。
    pub max_attempts: u32,
    /// 基础退避毫秒。
    pub base_delay_ms: u64,
    /// 单次退避上限毫秒。
    pub max_delay_ms: u64,
    /// full jitter 开关（false = 精确退避，供断言）。
    pub jitter: bool,
}

impl RetryPolicy {
    /// 读操作默认：5 次、base 500ms、max 8000ms、full jitter。
    pub const fn read_default() -> Self {
        Self {
            max_attempts: 5,
            base_delay_ms: 500,
            max_delay_ms: 8000,
            jitter: true,
        }
    }

    /// 写操作默认：1 次（快速失败不挂死）。
    pub const fn write_default() -> Self {
        Self {
            max_attempts: 1,
            base_delay_ms: 500,
            max_delay_ms: 8000,
            jitter: true,
        }
    }

    /// mesh 调用默认：1 次（代理业务调用不自动重试，避免副作用重复）。
    pub const fn mesh_default() -> Self {
        Self {
            max_attempts: 1,
            base_delay_ms: 500,
            max_delay_ms: 8000,
            jitter: true,
        }
    }

    /// 第 `attempt`（1-based）次重试前的退避毫秒（jitter 按策略施加）。
    pub fn delay_ms(&self, attempt: u32) -> u64 {
        let raw = exponential_delay_ms(self.base_delay_ms, self.max_delay_ms, attempt);
        if self.jitter {
            apply_full_jitter(raw, rand_unit())
        } else {
            raw
        }
    }
}

/// 纯函数：指数退避原始值 `min(max, base × 2^(attempt-1))`（语义规格 §2.3 冻结）。
pub fn exponential_delay_ms(base_ms: u64, max_ms: u64, attempt: u32) -> u64 {
    let attempt = attempt.max(1);
    let factor = 1u64.checked_shl(attempt - 1).unwrap_or(u64::MAX);
    base_ms.saturating_mul(factor).min(max_ms)
}

/// 纯函数：full jitter `[delay/2, delay]`（`unit_rand ∈ [0,1)`）。
pub fn apply_full_jitter(delay_ms: u64, unit_rand: f64) -> u64 {
    if delay_ms == 0 {
        return 0;
    }
    let low = delay_ms.div_ceil(2);
    let span = delay_ms - low;
    let unit = unit_rand.clamp(0.0, 1.0);
    low + (span as f64 * unit) as u64
}

/// 进程内伪随机 `[0,1)`：以系统时间纳秒为种子，无需新增依赖（jitter 仅需均匀性）。
fn rand_unit() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    ((nanos
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407))
        >> 11) as f64
        / (1u64 << 53) as f64
}
