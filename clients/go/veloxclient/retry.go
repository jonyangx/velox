package veloxclient

import (
	"math/rand"
	"time"
)

// RetryPolicy 重试策略（语义规格 §2.2 设置表）。
type RetryPolicy struct {
	// MaxAttempts 最大尝试次数（含首次；1 = 不重试）。
	MaxAttempts int
	// BaseDelayMs 基础退避毫秒。
	BaseDelayMs uint64
	// MaxDelayMs 单次退避上限毫秒。
	MaxDelayMs uint64
	// Jitter full jitter 开关（false = 精确退避，供断言）。
	Jitter bool
}

// ReadDefault 读操作默认：5 次、base 500ms、max 8000ms、full jitter。
func ReadDefault() RetryPolicy {
	return RetryPolicy{MaxAttempts: 5, BaseDelayMs: 500, MaxDelayMs: 8000, Jitter: true}
}

// WriteDefault 写操作默认：1 次（快速失败不挂死）。
func WriteDefault() RetryPolicy {
	return RetryPolicy{MaxAttempts: 1, BaseDelayMs: 500, MaxDelayMs: 8000, Jitter: true}
}

// MeshDefault mesh 调用默认：1 次（代理业务调用不自动重试，避免副作用重复）。
func MeshDefault() RetryPolicy {
	return RetryPolicy{MaxAttempts: 1, BaseDelayMs: 500, MaxDelayMs: 8000, Jitter: true}
}

// DelayMs 第 attempt（1-based）次重试前的退避毫秒（jitter 按策略施加）。
func (p RetryPolicy) DelayMs(attempt int) uint64 {
	raw := ExponentialDelayMs(p.BaseDelayMs, p.MaxDelayMs, attempt)
	if p.Jitter {
		return ApplyFullJitter(raw, rand.Float64())
	}
	return raw
}

// ExponentialDelayMs 纯函数：指数退避原始值 min(max, base × 2^(attempt-1))（语义规格 §2.3 冻结）。
func ExponentialDelayMs(baseMs, maxMs uint64, attempt int) uint64 {
	if attempt < 1 {
		attempt = 1
	}
	factor := uint64(1)
	for i := 0; i < attempt-1; i++ {
		next := factor << 1
		if next < factor { // 溢出饱和
			factor = ^uint64(0)
			break
		}
		factor = next
	}
	delay := baseMs * factor
	if delay/factor != baseMs { // 乘法溢出饱和
		delay = ^uint64(0)
	}
	if delay > maxMs {
		delay = maxMs
	}
	return delay
}

// ApplyFullJitter 纯函数：full jitter 取 [delay/2, delay]（unitRand ∈ [0,1)）。
func ApplyFullJitter(delayMs uint64, unitRand float64) uint64 {
	if delayMs == 0 {
		return 0
	}
	low := (delayMs + 1) / 2 // 向上取整除 2，等价 Rust div_ceil(2)
	span := delayMs - low
	if unitRand < 0 {
		unitRand = 0
	}
	if unitRand > 1 {
		unitRand = 1
	}
	return low + uint64(float64(span)*unitRand)
}

// backoffSleep 退避等待（可被任一通道打断；返回是否完整睡完）。
func backoffSleep(ms uint64, stopCh, closeCh <-chan struct{}) bool {
	timer := time.NewTimer(time.Duration(ms) * time.Millisecond)
	defer timer.Stop()
	select {
	case <-timer.C:
		return true
	case <-stopCh:
		return false
	case <-closeCh:
		return false
	}
}
