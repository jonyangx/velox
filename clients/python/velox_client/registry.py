"""registry 契约类型与注册生命周期（FR-2/AC-2；语义规格 §3 冻结口径）。

register → 内置心跳（TTL/3、失败快速重试、404 停任务）→ graceful deregister。
"""
from __future__ import annotations

import enum
import threading
import time
from dataclasses import dataclass, field
from typing import TYPE_CHECKING

from .errors import VeloxError
from .headers import InjectTarget
from .logger import ClientEvent
from .retry import backoff_sleep

if TYPE_CHECKING:  # pragma: no cover
    from .client import VeloxClient


@dataclass
class RegisterRequest:
    """注册请求（POST /api/v1/registry/services/{name}/instances）。"""

    service: str
    address: str
    port: int
    metadata: dict[str, str] = field(default_factory=dict)

    def with_metadata(self, key: str, value: str) -> "RegisterRequest":
        """追加一条元数据（返回新实例）。"""
        next_metadata = dict(self.metadata)
        next_metadata[key] = value
        return RegisterRequest(self.service, self.address, self.port, next_metadata)

    def body(self) -> dict[str, object]:
        """请求体（不含 service 路径段；空 metadata 序列化为 {}）。"""
        return {"address": self.address, "port": self.port, "metadata": self.metadata}


def register_request(service: str, address: str, port: int) -> RegisterRequest:
    """便捷构造（metadata 为空）。"""
    return RegisterRequest(service=service, address=address, port=port)


@dataclass
class InstanceView:
    """实例视图（registry 返回，全语言字段一致，snake_case JSON）。"""

    id: str
    service: str
    address: str
    port: int
    metadata: dict[str, str]
    seconds_since_heartbeat: int
    healthy: bool


@dataclass
class WatchResponse:
    """watch 长轮询响应（{"index":u64,"services":{...}}）。"""

    index: int
    services: dict[str, list[InstanceView]]


class DeregisterOutcome(enum.Enum):
    """注销结果（幂等口径，语义规格 §3.1）。"""

    DEREGISTERED = "deregistered"
    ALREADY_DEREGISTERED = "already_deregistered"


class HeartbeatState:
    """心跳任务共享状态（pause/resume/set_interval 立即生效于下一轮）。"""

    def __init__(self, interval_secs: int) -> None:
        self._mu = threading.Lock()
        self._paused = False
        self._interval_secs = interval_secs
        self._epoch = 0

    def epoch(self) -> int:
        with self._mu:
            return self._epoch

    def is_paused(self) -> bool:
        with self._mu:
            return self._paused

    def pause(self) -> None:
        """暂停心跳（已在途一次不受影响，下一轮起生效）。"""
        with self._mu:
            self._paused = True
            self._epoch += 1

    def resume(self) -> None:
        """恢复心跳。"""
        with self._mu:
            self._paused = False
            self._epoch += 1

    def interval_secs(self) -> int:
        with self._mu:
            return self._interval_secs

    def set_interval_secs(self, secs: int) -> None:
        """设置心跳间隔秒（立即生效于下一轮；<1 忽略）。"""
        if secs >= 1:
            with self._mu:
                self._interval_secs = secs
                self._epoch += 1


class HeartbeatControl:
    """心跳启停句柄（Q5）。"""

    def __init__(self, state: HeartbeatState) -> None:
        self._state = state

    def pause(self) -> None:
        self._state.pause()

    def resume(self) -> None:
        self._state.resume()

    def set_interval_secs(self, secs: int) -> None:
        self._state.set_interval_secs(secs)

    def interval_secs(self) -> int:
        return self._state.interval_secs()

    def is_paused(self) -> bool:
        return self._state.is_paused()


class InstanceHandle:
    """已注册实例句柄：id / heartbeat_control；显式 deregister 是主 API（Q6 口径）。"""

    def __init__(self, client: "VeloxClient", instance_id: str, service: str) -> None:
        self._client = client
        self._id = instance_id
        self._service = service
        self._state = HeartbeatState(client.settings.heartbeat_interval_secs)
        self._stop = threading.Event()
        self._deregistered = False
        self._auto_deregistering = False
        self._lock = threading.Lock()
        self._thread = threading.Thread(
            target=_heartbeat_loop, args=(client, self), daemon=True,
            name=f"velox-heartbeat-{service}-{instance_id}")
        client.register_background_thread(self._thread)
        self._thread.start()

    @property
    def id(self) -> str:
        """实例标识（UUID 字符串形态）。"""
        return self._id

    @property
    def service(self) -> str:
        """所属服务名。"""
        return self._service

    def heartbeat_control(self) -> HeartbeatControl:
        """心跳启停句柄。"""
        return HeartbeatControl(self._state)

    def is_deregistered(self) -> bool:
        """是否已注销（幂等判定）。"""
        return self._deregistered

    def stop_heartbeat(self) -> None:
        """停止心跳任务（deregister/close 调用）。"""
        self._stop.set()

    def mark_auto_deregistering(self) -> bool:
        """标记 close 兜底路径：避免与显式注销并发重复请求；False = 已注销。"""
        with self._lock:
            if self._deregistered or self._auto_deregistering:
                return False
            self._auto_deregistering = True
            self._deregistered = True
            return True

    def deregister(self) -> DeregisterOutcome:
        """注销（幂等）：本地已注销 / 服务端 404 → ALREADY_DEREGISTERED（语义规格 §3.1①）。"""
        with self._lock:
            if self._deregistered:
                return DeregisterOutcome.ALREADY_DEREGISTERED
            self._deregistered = True
        self.stop_heartbeat()
        url = (f"{self._client.settings.registry_endpoint}"
               f"/api/v1/registry/services/{self._service}/instances/{self._id}")
        try:
            self._client.do_ok("DELETE", url, InjectTarget.REGISTRY, "deregister",
                               self._client.settings.retry_write)
        except VeloxError as err:
            if err.kind is _api_kind() and err.code == "instance_not_found":
                self._client.untrack_live_handle(self._id)
                return DeregisterOutcome.ALREADY_DEREGISTERED
            # 注销失败复位标记，允许显式重试（幂等语义不吞错）。
            with self._lock:
                self._deregistered = False
            raise
        self._client.untrack_live_handle(self._id)
        return DeregisterOutcome.DEREGISTERED


def _api_kind():
    from .errors import ErrorKind

    return ErrorKind.API


def _heartbeat_loop(client: "VeloxClient", h: InstanceHandle) -> None:
    """心跳任务（守护线程）：间隔默认 ttl/3；失败快速重试（退避 ≤ 正常间隔）；404 → 停止（E3 终态）。"""
    url = (f"{client.settings.registry_endpoint}"
           f"/api/v1/registry/services/{h._service}/instances/{h._id}/heartbeat")
    consecutive = 0
    while not h._stop.is_set() and not client.is_closed():
        interval_ms = max(h._state.interval_secs(), 1) * 1000
        if h._state.is_paused():
            # 暂停中：等待状态变更/停止（50ms 粒度感知）。
            if not backoff_sleep(50, lambda: h._stop.is_set() or client.is_closed()):
                return
            continue
        epoch = h._state.epoch()
        completed = _sleep_or_change(interval_ms, lambda: h._state.epoch(), epoch,
                                     lambda: h._stop.is_set() or client.is_closed())
        if not completed:
            if h._stop.is_set() or client.is_closed():
                return
            continue  # 状态变更：下一轮以新间隔/暂停态重读
        if h._state.is_paused():
            continue
        # 单次心跳（写策略默认 max_attempts=1；后台任务按退避持续重试，语义规格 §3.1③）。
        try:
            client.do_ok("PUT", url, InjectTarget.REGISTRY, "heartbeat",
                         client.settings.retry_write)
            if consecutive > 0:
                client.emit(ClientEvent.RESUMED_RENEWAL, "heartbeat recovered")
                consecutive = 0
        except VeloxError as err:
            from .errors import ErrorKind

            if err.kind is ErrorKind.API and err.code == "instance_not_found":
                # 实例已被 TTL 剔除：任务停止并发 E3 终态，业务须重新 register。
                client.emit(ClientEvent.HEARTBEAT_FAILED_BACKOFF,
                            "terminal: instance_not_found (task stopped)")
                return
            consecutive += 1
            client.emit(ClientEvent.HEARTBEAT_FAILED_BACKOFF,
                        f"consecutive_failures={consecutive} error={err.describe()}")
            # 快速重试模式：退避间隔不超过正常心跳间隔（每 TTL 窗口至少 2 次尝试）。
            backoff = min(client.settings.retry_read.delay_ms(consecutive), interval_ms)
            if not backoff_sleep(backoff, lambda: h._stop.is_set() or client.is_closed()):
                return


def _sleep_or_change(ms: int, get_epoch, epoch: int, should_stop) -> bool:
    """等待 ms 或状态 epoch 变更（返回 False = 状态变更/停止，需重读状态）。"""
    deadline = time.monotonic() + ms / 1000
    while not should_stop():
        if get_epoch() != epoch:
            return False
        if time.monotonic() >= deadline:
            return True
        time.sleep(0.05)
    return False
