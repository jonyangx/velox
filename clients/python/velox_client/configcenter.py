"""配置读取与轮询 helper（FR-5/AC-5；语义规格 §5 冻结口径）。

429 too_many_requests 归可重试退避消化；404 config_not_found 透传稳定 code；
poll 首次立即回调、JSON 语义相等比较、Stop 退出；不依赖任何服务端 watch 能力。
"""
from __future__ import annotations

import threading
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Callable

from .errors import VeloxError
from .headers import InjectTarget

if TYPE_CHECKING:  # pragma: no cover
    from .client import VeloxClient

ConfigPollCallback = Callable[[str, dict[str, Any]], None]
"""配置轮询回调（值变化时触发；首次立即触发一次）。"""


@dataclass(frozen=True)
class PollHandle:
    """轮询句柄（stop 优雅退出；幂等）。"""

    _stop_event: threading.Event

    def stop(self) -> None:
        """停止轮询任务。"""
        self._stop_event.set()

    def is_stopped(self) -> bool:
        return self._stop_event.is_set()


def validate_poll_interval_ms(interval_ms: int) -> None:
    """纯函数：轮询间隔校验（≤0 构造期拒绝，语义规格 §5.2；Python int 允许负值）。"""
    if interval_ms <= 0:
        raise VeloxError.invalid_parameter("config_poll_interval_ms", "must be > 0")


def get_config(c: "VeloxClient", namespace: str) -> dict[str, Any]:
    """namespace 整读（GET /api/v1/config/{ns}；JSON 值原样保真）。"""
    if not namespace or not namespace.strip():
        raise VeloxError.invalid_parameter("namespace", "must not be empty")
    resp = c.do_json("GET", f"{c.settings.config_endpoint}/api/v1/config/{namespace}",
                     InjectTarget.CONFIG, "get_config", None, c.settings.retry_read)
    return resp if isinstance(resp, dict) else {}


def get_config_key(c: "VeloxClient", namespace: str, key: str) -> Any:
    """单键读取（GET /api/v1/config/{ns}/{key}；返回 JSON 原样值）。"""
    if not namespace or not namespace.strip():
        raise VeloxError.invalid_parameter("namespace", "must not be empty")
    if not key or not key.strip():
        raise VeloxError.invalid_parameter("key", "must not be empty")
    return c.do_json("GET", f"{c.settings.config_endpoint}/api/v1/config/{namespace}/{key}",
                     InjectTarget.CONFIG, "get_config_key", None, c.settings.retry_read)


def config_poll(
    c: "VeloxClient",
    namespace: str,
    interval_ms: int,
    callback: ConfigPollCallback,
) -> PollHandle:
    """配置轮询 helper（首次立即回调；值与上次不同才再回调；interval_ms > 0 校验）。"""
    validate_poll_interval_ms(interval_ms)
    handle = PollHandle(threading.Event())
    thread = threading.Thread(target=_poll_loop,
                              args=(c, handle, namespace, interval_ms, callback),
                              daemon=True, name=f"velox-config-poll-{namespace}")
    c.register_background_thread(thread)
    thread.start()
    return handle


def _poll_loop(
    c: "VeloxClient",
    handle: PollHandle,
    namespace: str,
    interval_ms: int,
    callback: ConfigPollCallback,
) -> None:
    from .retry import backoff_sleep

    last: dict[str, Any] | None = None
    while not handle.is_stopped() and not c.is_closed():
        # 拉取失败按读重试策略已在传输层消化；仍失败则本轮放弃，下轮再试。
        try:
            values = get_config(c, namespace)
            if last is None or not deep_equal(last, values):
                last = values
                callback(namespace, values)
        except VeloxError:
            pass  # 本轮放弃（轮询容忍失败；close 后由循环条件退出）
        if not backoff_sleep(interval_ms,
                             lambda: handle.is_stopped() or c.is_closed(),
                             stop_interval_s=min(interval_ms / 1000, 0.05) or 0.05):
            return


def deep_equal(a: Any, b: Any) -> bool:
    """JSON 值语义相等（对象键序无关；与 Rust serde Value 相等一致）。"""
    if a is b:
        return True
    if type(a) is not type(b):
        return False
    if isinstance(a, list) and isinstance(b, list):
        return len(a) == len(b) and all(deep_equal(x, y) for x, y in zip(a, b))
    if isinstance(a, dict) and isinstance(b, dict):
        if a.keys() != b.keys():
            return False
        return all(deep_equal(v, b[k]) for k, v in a.items())
    return a == b
