"""退避策略（FR-7 / 语义规格 §2.3）：指数退避 + full jitter，纯函数可测。"""
from __future__ import annotations

import random
import time
from dataclasses import dataclass
from typing import Callable


@dataclass(frozen=True)
class RetryPolicy:
    """重试策略（语义规格 §2.2 设置表）。"""

    max_attempts: int
    base_delay_ms: int
    max_delay_ms: int
    jitter: bool

    @staticmethod
    def read_default() -> "RetryPolicy":
        """读操作默认：5 次、base 500ms、max 8000ms、full jitter。"""
        return RetryPolicy(5, 500, 8000, True)

    @staticmethod
    def write_default() -> "RetryPolicy":
        """写操作默认：1 次（快速失败不挂死）。"""
        return RetryPolicy(1, 500, 8000, True)

    @staticmethod
    def mesh_default() -> "RetryPolicy":
        """mesh 调用默认：1 次（代理业务调用不自动重试，避免副作用重复）。"""
        return RetryPolicy(1, 500, 8000, True)

    def delay_ms(self, attempt: int) -> int:
        """第 attempt（1-based）次重试前的退避毫秒（jitter 按策略施加）。"""
        raw = exponential_delay_ms(self.base_delay_ms, self.max_delay_ms, attempt)
        if self.jitter:
            return apply_full_jitter(raw, random.random())
        return raw


def exponential_delay_ms(base_ms: int, max_ms: int, attempt: int) -> int:
    """纯函数：指数退避原始值 min(max, base × 2^(attempt-1))（语义规格 §2.3 冻结）。"""
    attempt = max(attempt, 1)
    delay = base_ms
    for _ in range(attempt - 1):
        next_delay = delay * 2
        if next_delay < delay:  # 溢出饱和（Python int 不溢出；防御性保留）
            delay = 1 << 62
            break
        delay = next_delay
    return min(delay, max_ms)


def apply_full_jitter(delay_ms_value: int, unit_rand: float) -> int:
    """纯函数：full jitter 取 [delay/2, delay]（unit_rand ∈ [0,1)）。"""
    if delay_ms_value == 0:
        return 0
    low = -(-delay_ms_value // 2)  # 向上取整除 2（Rust div_ceil(2) 等价）
    span = delay_ms_value - low
    unit = max(0.0, min(1.0, unit_rand))
    return low + int(span * unit)


def read_default() -> RetryPolicy:
    """模块级别名：读操作默认策略（RetryPolicy.read_default 同义）。"""
    return RetryPolicy.read_default()


def write_default() -> RetryPolicy:
    """模块级别名：写操作默认策略。"""
    return RetryPolicy.write_default()


def mesh_default() -> RetryPolicy:
    """模块级别名：mesh 调用默认策略。"""
    return RetryPolicy.mesh_default()


def delay_ms(policy: RetryPolicy, attempt: int) -> int:
    """模块级别名：按策略计算第 attempt 次重试退避毫秒（policy.delay_ms 同义）。"""
    return policy.delay_ms(attempt)


def backoff_sleep(ms: int, should_stop: Callable[[], bool], stop_interval_s: float = 0.05) -> bool:
    """可中断退避等待（should_stop 轮询；返回是否完整睡完）。"""
    deadline = time.monotonic() + ms / 1000
    while not should_stop():
        if time.monotonic() >= deadline:
            return True
        time.sleep(stop_interval_s)
    return False
