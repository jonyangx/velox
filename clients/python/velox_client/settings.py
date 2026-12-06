"""客户端设置（语义规格 §1.1 设置表冻结口径）。

地址解析优先级冻结：构造参数 > 环境变量 VELOX_CLIENT__* > 默认值；
build() 做全量校验，非法参数抛 Kind.INVALID_PARAMETER。
"""
from __future__ import annotations

import os
from dataclasses import dataclass, field
from urllib.parse import urlparse

from .errors import VeloxError
from .retry import RetryPolicy


@dataclass(frozen=True)
class SnapshotCacheSetting:
    """快照缓存设置（默认禁用；语义规格 §1.1）。

    enabled=True 时：二次读取命中快照；超过 max_staleness_secs 触发 live 刷新，失败则降级。
    refresh_interval_secs：后台刷新间隔秒（0 = 未启用后台刷新；启用时须 ≥1）。
    max_staleness_secs：最大陈旧容忍秒（显式传值；推荐默认 30；0 = 仅「拉取时刻」内命中）。
    """

    enabled: bool = False
    refresh_interval_secs: int = 0
    max_staleness_secs: int = 30


@dataclass
class ClientSettings:
    """客户端设置（已校验的完整形态；经 ClientSettings.builder()…build() 产出）。"""

    registry_endpoint: str
    config_endpoint: str
    mesh_endpoint: str
    heartbeat_ttl_secs: int
    heartbeat_interval_secs: int
    request_timeout_ms: int
    watch_timeout_secs: int
    watch_request_margin_ms: int
    retry_read: RetryPolicy
    retry_write: RetryPolicy
    retry_mesh: RetryPolicy
    snapshot_cache: SnapshotCacheSetting
    config_poll_interval_ms: int
    default_headers: list[tuple[str, str]] = field(default_factory=list)

    def watch_http_timeout_ms(self) -> int:
        """watch HTTP 读超时毫秒（watch_timeout_secs*1000 + margin；语义规格 §4）。"""
        return self.watch_timeout_secs * 1000 + self.watch_request_margin_ms

    @staticmethod
    def builder(env_lookup=None) -> "ClientSettingsBuilder":
        """构造构建器（env_lookup 可注入供测试，TC-17 三态口径）。"""
        return ClientSettingsBuilder(env_lookup)


class ClientSettingsBuilder:
    """设置构建器（未设置项走 env > 默认；env_lookup 可注入供测试，TC-17 三态口径）。"""

    def __init__(self, env_lookup=None) -> None:
        self._env_lookup = env_lookup if env_lookup is not None else (lambda k: os.environ.get(k))
        self._registry_endpoint: str | None = None
        self._config_endpoint: str | None = None
        self._mesh_endpoint: str | None = None
        self._heartbeat_ttl_secs: int | None = None
        self._heartbeat_interval_secs: int | None = None
        self._request_timeout_ms: int | None = None
        self._watch_timeout_secs: int | None = None
        self._watch_request_margin_ms: int | None = None
        self._retry_read: RetryPolicy | None = None
        self._retry_write: RetryPolicy | None = None
        self._retry_mesh: RetryPolicy | None = None
        self._snapshot_cache = SnapshotCacheSetting()
        self._config_poll_interval_ms: int | None = None
        self._default_headers: list[tuple[str, str]] = []

    def registry_endpoint(self, v: str) -> "ClientSettingsBuilder":
        self._registry_endpoint = v
        return self

    def config_endpoint(self, v: str) -> "ClientSettingsBuilder":
        self._config_endpoint = v
        return self

    def mesh_endpoint(self, v: str) -> "ClientSettingsBuilder":
        self._mesh_endpoint = v
        return self

    def heartbeat_ttl_secs(self, v: int) -> "ClientSettingsBuilder":
        self._heartbeat_ttl_secs = v
        return self

    def heartbeat_interval_secs(self, v: int) -> "ClientSettingsBuilder":
        self._heartbeat_interval_secs = v
        return self

    def request_timeout_ms(self, v: int) -> "ClientSettingsBuilder":
        self._request_timeout_ms = v
        return self

    def watch_timeout_secs(self, v: int) -> "ClientSettingsBuilder":
        self._watch_timeout_secs = v
        return self

    def watch_request_margin_ms(self, v: int) -> "ClientSettingsBuilder":
        self._watch_request_margin_ms = v
        return self

    def retry_read(self, v: RetryPolicy) -> "ClientSettingsBuilder":
        self._retry_read = v
        return self

    def retry_write(self, v: RetryPolicy) -> "ClientSettingsBuilder":
        self._retry_write = v
        return self

    def retry_mesh(self, v: RetryPolicy) -> "ClientSettingsBuilder":
        self._retry_mesh = v
        return self

    def snapshot_cache(self, v: SnapshotCacheSetting) -> "ClientSettingsBuilder":
        self._snapshot_cache = v
        return self

    def config_poll_interval_ms(self, v: int) -> "ClientSettingsBuilder":
        self._config_poll_interval_ms = v
        return self

    def default_header(self, name: str, value: str) -> "ClientSettingsBuilder":
        """追加一条默认 header（按序生效）。"""
        self._default_headers.append((name, value))
        return self

    def build(self) -> ClientSettings:
        """构建并全量校验（语义规格 §1.1 校验列）。"""
        registry_endpoint = resolve_endpoint(
            "registry_endpoint", self._registry_endpoint,
            "VELOX_CLIENT__REGISTRY_ENDPOINT", "http://127.0.0.1:8300", self._env_lookup)
        config_endpoint = resolve_endpoint(
            "config_endpoint", self._config_endpoint,
            "VELOX_CLIENT__CONFIG_ENDPOINT", "http://127.0.0.1:8200", self._env_lookup)
        mesh_endpoint = resolve_endpoint(
            "mesh_endpoint", self._mesh_endpoint,
            "VELOX_CLIENT__MESH_ENDPOINT", "http://127.0.0.1:8100", self._env_lookup)

        heartbeat_ttl_secs = self._heartbeat_ttl_secs if self._heartbeat_ttl_secs is not None else 30
        if heartbeat_ttl_secs < 1:
            raise VeloxError.invalid_parameter("heartbeat_ttl_secs", "must be >= 1")
        if self._heartbeat_interval_secs is not None:
            heartbeat_interval_secs = self._heartbeat_interval_secs
            if heartbeat_interval_secs < 1 or heartbeat_interval_secs >= heartbeat_ttl_secs:
                raise VeloxError.invalid_parameter(
                    "heartbeat_interval_secs",
                    f"must satisfy 1 <= x < heartbeat_ttl_secs({heartbeat_ttl_secs}), "
                    f"got {heartbeat_interval_secs}")
        else:
            heartbeat_interval_secs = max(heartbeat_ttl_secs // 3, 1)

        request_timeout_ms = self._request_timeout_ms if self._request_timeout_ms is not None else 5000
        if request_timeout_ms < 1:
            raise VeloxError.invalid_parameter("request_timeout_ms", "must be >= 1")
        watch_timeout_secs = self._watch_timeout_secs if self._watch_timeout_secs is not None else 30
        if watch_timeout_secs < 1 or watch_timeout_secs > 300:
            raise VeloxError.invalid_parameter(
                "watch_timeout_secs", f"must satisfy 1 <= x <= 300, got {watch_timeout_secs}")
        watch_request_margin_ms = (
            self._watch_request_margin_ms if self._watch_request_margin_ms is not None else 5000)

        retry_read = self._retry_read if self._retry_read is not None else RetryPolicy.read_default()
        retry_write = self._retry_write if self._retry_write is not None else RetryPolicy.write_default()
        retry_mesh = self._retry_mesh if self._retry_mesh is not None else RetryPolicy.mesh_default()
        for name, policy in (("retry_read", retry_read), ("retry_write", retry_write),
                             ("retry_mesh", retry_mesh)):
            if policy.max_attempts < 1:
                raise VeloxError.invalid_parameter(name, "max_attempts must be >= 1")

        snapshot_cache = self._snapshot_cache
        config_poll_interval_ms = (
            self._config_poll_interval_ms if self._config_poll_interval_ms is not None else 30000)
        if config_poll_interval_ms <= 0:
            raise VeloxError.invalid_parameter("config_poll_interval_ms", "must be > 0")

        return ClientSettings(
            registry_endpoint=registry_endpoint,
            config_endpoint=config_endpoint,
            mesh_endpoint=mesh_endpoint,
            heartbeat_ttl_secs=heartbeat_ttl_secs,
            heartbeat_interval_secs=heartbeat_interval_secs,
            request_timeout_ms=request_timeout_ms,
            watch_timeout_secs=watch_timeout_secs,
            watch_request_margin_ms=watch_request_margin_ms,
            retry_read=retry_read,
            retry_write=retry_write,
            retry_mesh=retry_mesh,
            snapshot_cache=snapshot_cache,
            config_poll_interval_ms=config_poll_interval_ms,
            default_headers=list(self._default_headers),
        )


def resolve_endpoint(
    name: str,
    explicit: str | None,
    env_key: str,
    default_value: str,
    env_lookup,
) -> str:
    """地址解析：构造参数 > 环境变量 > 默认值（语义规格 §1.2 冻结）。"""
    raw = default_value
    if explicit is not None and explicit != "":
        raw = explicit
    else:
        env = env_lookup(env_key)
        if env is not None and env != "":
            raw = env
    parsed = urlparse(raw)
    if parsed.scheme not in ("http", "https") or not parsed.hostname:
        raise VeloxError.invalid_parameter(
            name, f"must be absolute http(s) URL, got '{raw}'")
    return raw.rstrip("/")
