"""velox-client Python SDK 公开 API（同步主 API + threading 守护线程，A8 形态）。

跨语言语义规格（冻结口径）见 velox-mono/docs/specs/003-velox-client/semantic-spec.md。
"""
from .client import VeloxClient, create_client
from .settings import ClientSettings, ClientSettingsBuilder, SnapshotCacheSetting
from .errors import ErrorKind, TransportKind, VeloxError, normalize_error
from .retry import (
    RetryPolicy,
    apply_full_jitter,
    delay_ms,
    exponential_delay_ms,
    mesh_default,
    read_default,
    write_default,
)
from .logger import (
    SENSITIVE_HEADER_NAMES,
    ClientEvent,
    ClientLogger,
    NOOP_LOGGER,
    is_sensitive_header,
    redact_header_value,
)
from .headers import HeaderInjector, InjectContext, InjectTarget
from .snapshot import CachedEntry, Snapshot, SnapshotCache, now_ms
from .registry import (
    DeregisterOutcome,
    HeartbeatControl,
    InstanceHandle,
    InstanceView,
    RegisterRequest,
    WatchResponse,
    register_request,
)
from .discovery import list_instances_cached, list_instances_raw, list_services, refresh_instances
from .watch import ChangeEvent, WatchCallback, WatchHandle, clamp_watch_timeout, should_notify
from .configcenter import ConfigPollCallback, PollHandle, deep_equal
from .mesh import MeshRequest, MeshResponse, mesh_url

__all__ = [
    "VeloxClient",
    "create_client",
    "ClientSettings",
    "ClientSettingsBuilder",
    "SnapshotCacheSetting",
    "VeloxError",
    "ErrorKind",
    "TransportKind",
    "normalize_error",
    "RetryPolicy",
    "read_default",
    "write_default",
    "mesh_default",
    "delay_ms",
    "exponential_delay_ms",
    "apply_full_jitter",
    "ClientEvent",
    "ClientLogger",
    "NOOP_LOGGER",
    "SENSITIVE_HEADER_NAMES",
    "is_sensitive_header",
    "redact_header_value",
    "InjectTarget",
    "InjectContext",
    "HeaderInjector",
    "Snapshot",
    "SnapshotCache",
    "CachedEntry",
    "now_ms",
    "RegisterRequest",
    "register_request",
    "InstanceView",
    "InstanceHandle",
    "HeartbeatControl",
    "DeregisterOutcome",
    "WatchResponse",
    "list_services",
    "list_instances_raw",
    "list_instances_cached",
    "refresh_instances",
    "ChangeEvent",
    "WatchCallback",
    "WatchHandle",
    "clamp_watch_timeout",
    "should_notify",
    "ConfigPollCallback",
    "PollHandle",
    "deep_equal",
    "MeshRequest",
    "MeshResponse",
    "mesh_url",
]
