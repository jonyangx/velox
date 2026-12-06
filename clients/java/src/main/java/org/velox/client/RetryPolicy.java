package org.velox.client;

import java.util.concurrent.ThreadLocalRandom;

/** 重试策略（语义规格 §2.2 设置表）。 */
public final class RetryPolicy {

  /** 最大尝试次数（含首次；1 = 不重试）。 */
  public final int maxAttempts;
  /** 基础退避毫秒。 */
  public final long baseDelayMs;
  /** 单次退避上限毫秒。 */
  public final long maxDelayMs;
  /** full jitter 开关（false = 精确退避，供断言）。 */
  public final boolean jitter;

  public RetryPolicy(int maxAttempts, long baseDelayMs, long maxDelayMs, boolean jitter) {
    this.maxAttempts = maxAttempts;
    this.baseDelayMs = baseDelayMs;
    this.maxDelayMs = maxDelayMs;
    this.jitter = jitter;
  }

  /** 读操作默认：5 次、base 500ms、max 8000ms、full jitter。 */
  public static RetryPolicy readDefault() {
    return new RetryPolicy(5, 500, 8000, true);
  }

  /** 写操作默认：1 次（快速失败不挂死）。 */
  public static RetryPolicy writeDefault() {
    return new RetryPolicy(1, 500, 8000, true);
  }

  /** mesh 调用默认：1 次（代理业务调用不自动重试，避免副作用重复）。 */
  public static RetryPolicy meshDefault() {
    return new RetryPolicy(1, 500, 8000, true);
  }

  /** 第 attempt（1-based）次重试前的退避毫秒（jitter 按策略施加）。 */
  public long delayMs(int attempt) {
    long raw = exponentialDelayMs(baseDelayMs, maxDelayMs, attempt);
    return jitter ? applyFullJitter(raw, ThreadLocalRandom.current().nextDouble()) : raw;
  }

  /** 纯函数：指数退避原始值 min(max, base × 2^(attempt-1))（语义规格 §2.3 冻结）。 */
  public static long exponentialDelayMs(long baseMs, long maxMs, int attempt) {
    int n = Math.max(attempt, 1);
    long delay = baseMs;
    for (int i = 1; i < n; i++) {
      long next = delay << 1;
      if (next < delay) { // 溢出饱和
        delay = Long.MAX_VALUE;
        break;
      }
      delay = next;
    }
    if (delay < 0) {
      delay = Long.MAX_VALUE;
    }
    return Math.min(delay, maxMs);
  }

  /** 纯函数：full jitter 取 [delay/2, delay]（unitRand ∈ [0,1)）。 */
  public static long applyFullJitter(long delayMs, double unitRand) {
    if (delayMs == 0) {
      return 0;
    }
    long low = (delayMs + 1) / 2; // 向上取整除 2（Rust div_ceil(2) 等价）
    long span = delayMs - low;
    double u = Math.max(0.0, Math.min(1.0, unitRand));
    return low + (long) (span * u);
  }
}
