"""可观测性钩子（NFR-4）与日志红线（NFR-7）。

事件清单 E1–E8 冻结（语义规格 §7.2）；默认 no-op 实现；SDK 不接管全局日志（章程硬性规范 7）。
"""
from __future__ import annotations

import enum
from typing import Protocol

SENSITIVE_HEADER_NAMES: tuple[str, ...] = (
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
)


class ClientEvent(enum.Enum):
    """SDK 关键事件（E1–E8，语义规格 §7.2 冻结）。"""

    REGISTER_OK = "E1_register_ok"
    REGISTER_FAILED = "E2_register_failed"
    HEARTBEAT_FAILED_BACKOFF = "E3_heartbeat_failed_backoff"
    DEGRADED_READ = "E4_degraded_read"
    WRITE_FAIL_FAST = "E5_write_fail_fast"
    RESUMED_RENEWAL = "E6_resumed_renewal"
    AUTO_DEREGISTER_TRIGGERED = "E7_auto_deregister_triggered"
    WATCH_RECONNECT = "E8_watch_reconnect"


class ClientLogger(Protocol):
    """日志钩子扩展点：默认 no-op；业务注入惯用日志门面。"""

    def event(self, event: ClientEvent, detail: str) -> None:
        """接收事件与脱敏后的详情。"""
        ...


class _NoopLogger:
    def event(self, event: ClientEvent, detail: str) -> None:  # noqa: ARG002
        return None


NOOP_LOGGER: ClientLogger = _NoopLogger()


def is_sensitive_header(name: str) -> bool:
    """判断 header 名是否敏感（大小写不敏感）。"""
    return name.lower() in SENSITIVE_HEADER_NAMES


def redact_header_value(name: str, value: str) -> str:
    """脱敏 header 值为 <redacted>（header 名保留；语义规格 §7.3）。"""
    return "<redacted>" if is_sensitive_header(name) else value
