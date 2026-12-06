"""watch 长轮询订阅（FR-4/AC-4 四分支；语义规格 §4 冻结口径）。

状态机：首轮缺省 index 立即快照 → 循环带 index 长轮询（timeout_secs 钳制 ≤300 后发出）→
响应内 index 纠正本地游标 → 空转不回调、index 变化才回调 →
失败按读退避重建（E8）并从最后 index 恢复 → stop/close 退出。
"""
from __future__ import annotations

import json
import threading
from dataclasses import dataclass
from typing import TYPE_CHECKING, Callable

from .errors import VeloxError, normalize_error
from .headers import InjectTarget
from .logger import ClientEvent
from .registry import WatchResponse, InstanceView

if TYPE_CHECKING:  # pragma: no cover
    from .client import VeloxClient


@dataclass(frozen=True)
class ChangeEvent:
    """watch 变更事件（响应内 index + 全量服务快照）。"""

    index: int
    services: dict[str, list[InstanceView]]


WatchCallback = Callable[[ChangeEvent], None]
"""watch 回调（消费主形态；index 变化才触发）。"""


class WatchHandle:
    """watch 会话句柄（stop 优雅退出；幂等）。"""

    def __init__(self) -> None:
        self._stop_event = threading.Event()
        self._callbacks: list[WatchCallback] = []
        self._mu = threading.Lock()

    def on_change(self, cb: WatchCallback) -> None:
        """注册回调（跨语言主形态；index 变化才触发）。"""
        with self._mu:
            self._callbacks.append(cb)

    def dispatch(self, event: ChangeEvent) -> None:
        """SPI：会话循环派发事件（业务勿直接调用）。"""
        with self._mu:
            callbacks = list(self._callbacks)
        for cb in callbacks:
            cb(event)

    def stop(self) -> None:
        """优雅退出长轮询任务（幂等）。"""
        self._stop_event.set()

    def is_stopped(self) -> bool:
        return self._stop_event.is_set()


def clamp_watch_timeout(requested_secs: int) -> int:
    """纯函数：watch timeout 钳制（>300 → 300；<1 → 1；语义规格 §4 冻结）。"""
    return max(1, min(requested_secs, 300))


def should_notify(has_notified: bool, last_notified: int, resp_index: int) -> bool:
    """纯函数：是否回调（index 变化才回调；首轮未通知 → 回调）。"""
    return (not has_notified) or last_notified != resp_index


def watch(c: "VeloxClient", callback: WatchCallback | None) -> WatchHandle:
    """新建 watch 会话（client.watch 专用入口；单长轮询守护线程）。"""
    handle = WatchHandle()
    if callback is not None:
        handle.on_change(callback)
    thread = threading.Thread(target=_session_loop, args=(c, handle), daemon=True,
                              name="velox-watch")
    c.register_background_thread(thread)
    thread.start()
    return handle


def _parse_watch_response(body: str) -> WatchResponse:
    try:
        tree = json.loads(body)
    except ValueError as err:
        raise ValueError(f"watch response is not valid JSON: {err}") from err
    if not isinstance(tree, dict):
        raise ValueError("watch response is not an object")
    index = tree.get("index")
    if not isinstance(index, int) or isinstance(index, bool) or index < 0:
        raise ValueError(f"watch index invalid: {index!r}")
    services: dict[str, list[InstanceView]] = {}
    raw_services = tree.get("services") or {}
    if isinstance(raw_services, dict):
        for name, instances in raw_services.items():
            list_instances: list[InstanceView] = []
            if isinstance(instances, list):
                for item in instances:
                    if isinstance(item, dict):
                        list_instances.append(_parse_instance(item))
            services[str(name)] = list_instances
    return WatchResponse(index=index, services=services)


def _parse_instance(item: dict) -> InstanceView:
    """契约 dict → InstanceView（snake_case JSON）。"""
    return InstanceView(
        id=str(item.get("id", "")),
        service=str(item.get("service", "")),
        address=str(item.get("address", "")),
        port=int(item.get("port", 0)),
        metadata={str(k): str(v) for k, v in (item.get("metadata") or {}).items()},
        seconds_since_heartbeat=int(item.get("seconds_since_heartbeat", 0)),
        healthy=bool(item.get("healthy", False)),
    )


def _session_loop(c: "VeloxClient", handle: WatchHandle) -> None:
    from .retry import backoff_sleep

    timeout_secs = clamp_watch_timeout(c.settings.watch_timeout_secs)
    http_timeout_s = c.settings.watch_http_timeout_ms() / 1000
    cursor: int | None = None
    last_notified: int | None = None
    attempt = 0
    while not handle.is_stopped() and not c.is_closed():
        url = (f"{c.settings.registry_endpoint}"
               f"/api/v1/registry/watch?timeout_secs={timeout_secs}")
        if cursor is not None:
            url += f"&index={cursor}"
        try:
            status, _headers, text = c.execute_with_retry(
                "GET", url, InjectTarget.REGISTRY, "watch", None, None,
                c.settings.retry_read, http_timeout_s)
        except VeloxError as err:
            if handle.is_stopped() or c.is_closed():
                return
            attempt += 1
            c.emit(ClientEvent.WATCH_RECONNECT,
                   f"attempt={attempt} cursor={cursor} error={err.describe()}")
            if not backoff_sleep(c.settings.retry_read.delay_ms(attempt),
                                 lambda: handle.is_stopped() or c.is_closed()):
                return
            continue
        if not (200 <= status < 300):
            attempt += 1
            verr = normalize_error(status, text)
            c.emit(ClientEvent.WATCH_RECONNECT,
                   f"attempt={attempt} cursor={cursor} error={verr.describe()}")
            if not backoff_sleep(c.settings.retry_read.delay_ms(attempt),
                                 lambda: handle.is_stopped() or c.is_closed()):
                return
            continue
        attempt = 0
        try:
            parsed = _parse_watch_response(text)
        except (ValueError, json.JSONDecodeError) as err:
            # 响应非合法 JSON / index 非法：按读退避重建（与传输失败同路径，E8）。
            attempt += 1
            c.emit(ClientEvent.WATCH_RECONNECT,
                   f"attempt={attempt} cursor={cursor} error=invalid watch response: {err}")
            if not backoff_sleep(c.settings.retry_read.delay_ms(attempt),
                                 lambda: handle.is_stopped() or c.is_closed()):
                return
            continue
        # 以响应内 index 纠正本地游标（无窗口丢失）；空转不回调、index 变化才回调。
        cursor = parsed.index
        if should_notify(last_notified is not None, last_notified or 0, parsed.index):
            last_notified = parsed.index
            handle.dispatch(ChangeEvent(index=parsed.index, services=parsed.services))
