"""带降级标识的快照与内存缓存（AC-3③ / AC-9①；语义规格 §8）。

SDK 不落盘任何数据——缓存即内存快照，进程重启即重建。
"""
from __future__ import annotations

import threading
import time
from dataclasses import dataclass
from typing import Generic, TypeVar

T = TypeVar("T")


def now_ms() -> int:
    """当前毫秒时间戳（快照年龄计算）。"""
    return int(time.time() * 1000)


@dataclass(frozen=True)
class Snapshot(Generic[T]):
    """带降级标识的快照（degraded=True 表示命中陈旧缓存）。"""

    data: T
    degraded: bool
    fetched_at_ms: int


@dataclass
class CachedEntry(Generic[T]):
    """单条目缓存。"""

    data: T
    fetched_at_ms: int

    def age_ms(self, at_ms: int) -> int:
        """距拉取时刻的毫秒年龄（时钟回拨兜底为 0）。"""
        return max(at_ms - self.fetched_at_ms, 0)


class SnapshotCache(Generic[T]):
    """线程安全快照缓存（per service 键）。"""

    def __init__(self) -> None:
        self._mu = threading.Lock()
        self._entries: dict[str, CachedEntry[T]] = {}

    def get(self, key: str) -> CachedEntry[T] | None:
        with self._mu:
            return self._entries.get(key)

    def put(self, key: str, data: T) -> None:
        with self._mu:
            self._entries[key] = CachedEntry(data=data, fetched_at_ms=now_ms())
