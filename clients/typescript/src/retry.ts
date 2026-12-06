/** 重试策略（语义规格 §2.2 设置表）。 */
export interface RetryPolicy {
  /** 最大尝试次数（含首次；1 = 不重试）。 */
  maxAttempts: number;
  /** 基础退避毫秒。 */
  baseDelayMs: number;
  /** 单次退避上限毫秒。 */
  maxDelayMs: number;
  /** full jitter 开关（false = 精确退避，供断言）。 */
  jitter: boolean;
}

/** 读操作默认：5 次、base 500ms、max 8000ms、full jitter。 */
export function readDefault(): RetryPolicy {
  return {maxAttempts: 5, baseDelayMs: 500, maxDelayMs: 8000, jitter: true};
}

/** 写操作默认：1 次（快速失败不挂死）。 */
export function writeDefault(): RetryPolicy {
  return {maxAttempts: 1, baseDelayMs: 500, maxDelayMs: 8000, jitter: true};
}

/** mesh 调用默认：1 次（代理业务调用不自动重试，避免副作用重复）。 */
export function meshDefault(): RetryPolicy {
  return {maxAttempts: 1, baseDelayMs: 500, maxDelayMs: 8000, jitter: true};
}

/** 第 attempt（1-based）次重试前的退避毫秒（jitter 按策略施加）。 */
export function delayMs(policy: RetryPolicy, attempt: number): number {
  const raw = exponentialDelayMs(policy.baseDelayMs, policy.maxDelayMs, attempt);
  return policy.jitter ? applyFullJitter(raw, Math.random()) : raw;
}

/** 纯函数：指数退避原始值 min(max, base × 2^(attempt-1))（语义规格 §2.3 冻结）。 */
export function exponentialDelayMs(baseMs: number, maxMs: number, attempt: number): number {
  const n = Math.max(attempt, 1);
  let delay = baseMs;
  for (let i = 1; i < n; i++) {
    const next = delay * 2;
    if (next < delay || !Number.isFinite(next)) {
      delay = Number.MAX_SAFE_INTEGER;
      break;
    }
    delay = next;
  }
  return Math.min(delay, maxMs);
}

/** 纯函数：full jitter 取 [delay/2, delay]（unitRand ∈ [0,1)）。 */
export function applyFullJitter(delayMsValue: number, unitRand: number): number {
  if (delayMsValue === 0) {
    return 0;
  }
  const low = Math.ceil(delayMsValue / 2); // 向上取整除 2（Rust div_ceil(2) 等价）
  const span = delayMsValue - low;
  const u = Math.max(0, Math.min(1, unitRand));
  return low + Math.floor(span * u);
}

/** 可中断 sleep（stop/close/abort 即中断；返回是否完整睡完）。 */
export function sleepMs(ms: number, signal?: AbortSignal): Promise<boolean> {
  return new Promise((resolve) => {
    if (signal?.aborted) {
      resolve(false);
      return;
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve(true);
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      resolve(false);
    };
    signal?.addEventListener("abort", onAbort, {once: true});
  });
}
