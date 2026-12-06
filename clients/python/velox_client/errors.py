"""统一错误契约（FR-7/AC-7；语义规格 §2 冻结口径）：六类错误 + 稳定 code 透传 + 可重试分类。"""
from __future__ import annotations

import enum


class TransportKind(enum.Enum):
    """传输层故障类别（语义规格 §2.1）。"""

    CONNECTION_REFUSED = "connection refused"
    TIMEOUT = "timeout"
    DNS_FAILURE = "dns failure"
    OTHER = "transport error"


class ErrorKind(enum.Enum):
    """错误类别（六类，语义规格 §2.1）。"""

    API = "api"
    UNKNOWN_RESPONSE = "unknown_response"
    TRANSPORT = "transport"
    INVALID_PARAMETER = "invalid_parameter"
    NO_SNAPSHOT = "no_snapshot"
    CLOSED = "closed"


class VeloxError(Exception):
    """SDK 统一错误（字段按 kind 有效；message 不本地化）。"""

    def __init__(
        self,
        kind: ErrorKind,
        *,
        code: str = "",
        message: str = "",
        status: int = 0,
        detail: str = "",
        transport: TransportKind | None = None,
        endpoint: str = "",
        param_name: str = "",
        reason: str = "",
    ) -> None:
        self.kind = kind
        self.code = code
        self.message = message
        self.status = status
        self.detail = detail
        self.transport = transport
        self.endpoint = endpoint
        self.param_name = param_name
        self.reason = reason
        super().__init__(self._display())

    def _display(self) -> str:
        if self.kind is ErrorKind.API:
            return f"api error: code={self.code}, status={self.status}, message={self.message}"
        if self.kind is ErrorKind.UNKNOWN_RESPONSE:
            return f"unknown response: status={self.status}, detail={self.detail}"
        if self.kind is ErrorKind.TRANSPORT:
            return f"transport: {self.transport.value if self.transport else ''} -> {self.endpoint}"
        if self.kind is ErrorKind.INVALID_PARAMETER:
            return f"invalid parameter: {self.param_name}: {self.reason}"
        if self.kind is ErrorKind.NO_SNAPSHOT:
            return f"no snapshot: {self.endpoint}"
        return "client closed"

    @classmethod
    def api(cls, code: str, message: str, status: int) -> "VeloxError":
        return cls(ErrorKind.API, code=code, message=message, status=status)

    @classmethod
    def unknown_response(cls, status: int, detail: str) -> "VeloxError":
        return cls(ErrorKind.UNKNOWN_RESPONSE, status=status, detail=detail)

    @classmethod
    def transport_error(cls, kind: TransportKind, endpoint: str) -> "VeloxError":
        return cls(ErrorKind.TRANSPORT, transport=kind, endpoint=endpoint)

    @classmethod
    def invalid_parameter(cls, param_name: str, reason: str) -> "VeloxError":
        return cls(ErrorKind.INVALID_PARAMETER, param_name=param_name, reason=reason)

    @classmethod
    def no_snapshot(cls, endpoint: str) -> "VeloxError":
        return cls(ErrorKind.NO_SNAPSHOT, endpoint=endpoint)

    @classmethod
    def closed(cls) -> "VeloxError":
        return cls(ErrorKind.CLOSED)

    def is_retryable(self) -> bool:
        """冻结的可重试分类（语义规格 §2.2）：Transport + 5xx + 429 可重试，其余不可。"""
        if self.kind is ErrorKind.TRANSPORT:
            return True
        if self.kind is ErrorKind.API:
            return self.status >= 500 or self.code == "too_many_requests"
        return False

    def is_degraded(self) -> bool:
        """恒为 False：降级成功不是错误，降级经 Snapshot.degraded 表达。"""
        return False

    def describe(self) -> str:
        """错误单行摘要（不含凭据；日志红线）。"""
        if self.kind is ErrorKind.API:
            return f"api code={self.code} status={self.status} message={self.message}"
        if self.kind is ErrorKind.UNKNOWN_RESPONSE:
            return f"unknown_response status={self.status} detail={self.detail}"
        if self.kind is ErrorKind.TRANSPORT:
            kind = self.transport.value if self.transport else ""
            return f"transport kind={kind} endpoint={self.endpoint}"
        if self.kind is ErrorKind.INVALID_PARAMETER:
            return f"invalid_parameter {self.param_name}: {self.reason}"
        if self.kind is ErrorKind.NO_SNAPSHOT:
            return f"no_snapshot endpoint={self.endpoint}"
        return "closed"


def normalize_error(status: int, body: str) -> VeloxError:
    """状态码与 body 归一为错误（语义规格 §2.4 冻结）：{"code","message"} → Api；否则 UnknownResponse。"""
    import json

    text = (body or "").strip()
    parsed = None
    if text:
        try:
            parsed = json.loads(text)
        except ValueError:
            parsed = None
    if isinstance(parsed, dict):
        raw_code = parsed.get("code")
        raw_message = parsed.get("message")
        if isinstance(raw_code, str):
            message = raw_message if isinstance(raw_message, str) else ""
            return VeloxError.api(raw_code, message, status)
    return VeloxError.unknown_response(status, text[:256])


def classify_transport_error(err: BaseException) -> TransportKind:
    """Go 传输层错误 → TransportKind 分类（语义规格 §2.1；沿 cause 链判定）。"""
    import httpx
    import socket

    cur: BaseException | None = err
    while cur is not None:
        if isinstance(cur, socket.gaierror):
            return TransportKind.DNS_FAILURE
        if isinstance(cur, ConnectionRefusedError):
            return TransportKind.CONNECTION_REFUSED
        if isinstance(cur, (TimeoutError, socket.timeout)):
            return TransportKind.TIMEOUT
        cur = cur.__cause__ or cur.__context__
    if isinstance(err, httpx.TimeoutException):
        return TransportKind.TIMEOUT
    if isinstance(err, httpx.ConnectError):
        return TransportKind.CONNECTION_REFUSED
    if isinstance(err, httpx.HTTPError):
        return TransportKind.OTHER
    return TransportKind.OTHER
