"""服务发现（FR-3/AC-3；语义规格 §8）：单次查询 + 可选快照缓存与降级读。"""
from __future__ import annotations

from typing import TYPE_CHECKING

from .errors import VeloxError
from .headers import InjectTarget
from .logger import ClientEvent
from .snapshot import Snapshot, now_ms
from .registry import InstanceView

if TYPE_CHECKING:  # pragma: no cover
    from .client import VeloxClient


def list_services(c: "VeloxClient") -> list[str]:
    """服务名列表（GET /api/v1/registry/services）。"""
    resp = c.do_json("GET", f"{c.settings.registry_endpoint}/api/v1/registry/services",
                     InjectTarget.REGISTRY, "list_services", None, c.settings.retry_read)
    return [str(v) for v in resp] if isinstance(resp, list) else []


def list_instances_raw(c: "VeloxClient", service: str, healthy_only: bool) -> list["InstanceView"]:
    """实例列表（GET .../instances；healthy_only=True 走服务端 ?healthy=true 过滤）。"""
    if not service or not service.strip():
        raise VeloxError.invalid_parameter("service", "must not be empty")
    url = f"{c.settings.registry_endpoint}/api/v1/registry/services/{service}/instances"
    if healthy_only:
        url += "?healthy=true"
    resp = c.do_json("GET", url, InjectTarget.REGISTRY, "list_instances", None,
                     c.settings.retry_read)
    return [_parse_instance(v) for v in resp] if isinstance(resp, list) else []


def _parse_instance(item: dict) -> InstanceView:
    """契约 dict → InstanceView（snake_case JSON 字段）。"""
    return InstanceView(
        id=str(item.get("id", "")),
        service=str(item.get("service", "")),
        address=str(item.get("address", "")),
        port=int(item.get("port", 0)),
        metadata={str(k): str(v) for k, v in (item.get("metadata") or {}).items()},
        seconds_since_heartbeat=int(item.get("seconds_since_heartbeat", 0)),
        healthy=bool(item.get("healthy", False)),
    )


def list_instances_cached(
    c: "VeloxClient", service: str, healthy_only: bool
) -> Snapshot[list["InstanceView"]]:
    """带缓存的实例列表（AC-3③ / AC-9① 降级语义；需启用 snapshot_cache）。

    年龄 ≤ max_staleness → 命中快照（degraded=False）；超龄先试 live 刷新，
    live 失败且有缓存 → 降级快照（degraded=True + E4）；无缓存 → KindNoSnapshot 错误。
    """
    cache_setting = c.settings.snapshot_cache
    if not cache_setting.enabled:
        raise VeloxError.invalid_parameter("snapshot_cache",
                                           "cache disabled: use list_instances instead")
    cache_key = f"{service}?healthy={healthy_only}"
    max_staleness_ms = cache_setting.max_staleness_secs * 1000
    entry = c.discovery_cache.get(cache_key)
    if entry is not None and entry.age_ms(now_ms()) <= max_staleness_ms:
        return Snapshot(data=entry.data, degraded=False, fetched_at_ms=entry.fetched_at_ms)
    try:
        data = list_instances_raw(c, service, healthy_only)
    except VeloxError as err:
        stale = c.discovery_cache.get(cache_key)
        if stale is not None:
            c.emit(ClientEvent.DEGRADED_READ,
                   f"service={service} age_ms={stale.age_ms(now_ms())} trigger={err.describe()}")
            return Snapshot(data=stale.data, degraded=True, fetched_at_ms=stale.fetched_at_ms)
        raise VeloxError.no_snapshot(c.settings.registry_endpoint) from err
    c.discovery_cache.put(cache_key, data)
    return Snapshot(data=data, degraded=False, fetched_at_ms=now_ms())


def refresh_instances(c: "VeloxClient", service: str, healthy_only: bool) -> list["InstanceView"]:
    """显式刷新（AC-3③「可显式刷新」）：强制 live 拉取并更新缓存。"""
    data = list_instances_raw(c, service, healthy_only)
    if c.settings.snapshot_cache.enabled:
        c.discovery_cache.put(f"{service}?healthy={healthy_only}", data)
    return data
