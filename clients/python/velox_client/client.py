"""velox 客户端（进程内库；Python 实现，同步主 API + threading 守护线程，A8 形态）。

封装三件套既有 /api/v1/ HTTP+JSON 业务接入面（服务端零改造）。
跨语言语义规格（冻结口径）见 velox-mono/docs/specs/003-velox-client/semantic-spec.md。
"""
from __future__ import annotations

import atexit
import json
import threading
import time
from typing import Any

import httpx

from .configcenter import ConfigPollCallback, PollHandle, config_poll, get_config, get_config_key
from .discovery import (
    list_instances_cached,
    list_instances_raw,
    list_services,
    refresh_instances,
)
from .errors import TransportKind, VeloxError, classify_transport_error, normalize_error
from .headers import HeaderInjector, InjectContext, InjectTarget
from .logger import ClientEvent, ClientLogger, NOOP_LOGGER
from .mesh import MeshRequest, MeshResponse, invoke
from .registry import (
    DeregisterOutcome,
    InstanceHandle,
    InstanceView,
    RegisterRequest,
)
from .settings import ClientSettings, ClientSettingsBuilder
from .snapshot import Snapshot, SnapshotCache
from .watch import WatchCallback, WatchHandle, watch as watch_start

__all__ = [
    "VeloxClient",
    "create_client",
]

_SETTER_FIELDS = (
    "registry_endpoint",
    "config_endpoint",
    "mesh_endpoint",
    "heartbeat_ttl_secs",
    "heartbeat_interval_secs",
    "request_timeout_ms",
    "watch_timeout_secs",
    "watch_request_margin_ms",
    "retry_read",
    "retry_write",
    "retry_mesh",
    "snapshot_cache",
    "config_poll_interval_ms",
)


class VeloxClient:
    """velox 客户端（进程内库；线程安全，可多线程共享）。

    构造即校验设置；退出兜底：close() 停全部后台任务并尽力而为注销（2s/实例，E7）；
    atexit 兜底注册（映射表口径）；显式 deregister 是主 API。
    """

    def __init__(self, settings: ClientSettings | None = None, *, _transport: Any = None,
                 **options: Any) -> None:
        """构造（settings 缺省时经 kwargs 构建并校验；_transport 为测试注入口，业务勿用）。"""
        if settings is None:
            builder = ClientSettingsBuilder()
            headers = options.pop("default_headers", [])
            for name in _SETTER_FIELDS:
                if name in options:
                    getattr(builder, name)(options.pop(name))
            if options:
                unknown = ", ".join(sorted(options))
                raise VeloxError.invalid_parameter("options", f"unknown options: {unknown}")
            for h_name, h_value in headers:
                builder.default_header(h_name, h_value)
            settings = builder.build()
        self.settings = settings
        self._closed = threading.Event()
        self._mu = threading.Lock()
        self._injector: HeaderInjector | None = None
        self._logger: ClientLogger = NOOP_LOGGER
        self._http = httpx.Client(timeout=settings.request_timeout_ms / 1000,
                                  transport=_transport)
        # SPI：发现快照缓存（discovery 模块使用）。
        self.discovery_cache: SnapshotCache[list] = SnapshotCache()
        self._live_handles: dict[str, InstanceHandle] = {}
        self._background_threads: list[threading.Thread] = []
        self._threads_mu = threading.Lock()
        # 退出兜底（Q6/语义规格 §3.1⑤）：atexit → close → 尽力而为注销；
        # 不保证成功，显式 deregister 是主 API。未注销退出由 registry TTL 剔除兜底。
        atexit.register(self.close)

    # —— SPI：SDK 子模块内部口（业务勿直接使用） ——

    def is_closed(self) -> bool:
        return self._closed.is_set()

    def ensure_open(self) -> None:
        if self._closed.is_set():
            raise VeloxError.closed()

    def emit(self, event: ClientEvent, detail: str) -> None:
        """SPI：发出事件（无 logger 时 no-op）。"""
        self._logger.event(event, detail)

    def register_background_thread(self, t: threading.Thread) -> None:
        """SPI：登记后台线程（close 时统一 join，有界 5s）。"""
        with self._threads_mu:
            self._background_threads.append(t)

    def track_live_handle(self, h: InstanceHandle) -> None:
        """SPI：登记仍注册中的实例（close 兜底注销对象）。"""
        with self._mu:
            self._live_handles[h.id] = h

    def untrack_live_handle(self, instance_id: str) -> None:
        """SPI：注销完成移除登记。"""
        with self._mu:
            self._live_handles.pop(instance_id, None)

    # —— 扩展点 ——

    def set_header_injector(self, injector: HeaderInjector | None) -> None:
        """设置 header 注入器（作用于全部出站请求；默认不注入任何头，AC-8③）。"""
        with self._mu:
            self._injector = injector

    def set_logger(self, logger: ClientLogger) -> None:
        """设置日志钩子（默认 no-op；不接管全局日志）。"""
        with self._mu:
            self._logger = logger if logger is not None else NOOP_LOGGER

    # —— FR-2 生命周期（写操作默认 max_attempts=1 快速失败） ——

    def register(self, req: RegisterRequest) -> InstanceHandle:
        """注册实例并启动内置心跳任务（间隔默认 ttl/3；重复 register = 新实例，业务应避免）。"""
        self.ensure_open()
        if not req.service or not req.service.strip():
            raise VeloxError.invalid_parameter("service", "must not be empty")
        if not req.address or not req.address.strip():
            raise VeloxError.invalid_parameter("address", "must not be empty")
        url = (f"{self.settings.registry_endpoint}"
               f"/api/v1/registry/services/{req.service}/instances")
        try:
            resp = self.do_json("POST", url, InjectTarget.REGISTRY, "register", req.body(),
                                self.settings.retry_write)
        except VeloxError as err:
            self.emit(ClientEvent.REGISTER_FAILED,
                      f"service={req.service} error={err.describe()}")
            self.emit(ClientEvent.WRITE_FAIL_FAST, "register failed fast")
            raise
        instance_id = str(resp.get("id", "")) if isinstance(resp, dict) else ""
        if not instance_id:
            raise VeloxError.unknown_response(200, "register response missing id")
        self.emit(ClientEvent.REGISTER_OK, f"service={req.service}")
        handle = InstanceHandle(self, instance_id, req.service)
        self.track_live_handle(handle)
        return handle

    def deregister(self, handle: InstanceHandle) -> DeregisterOutcome:
        """注销实例（幂等：本地已注销 / 服务端 404 均 ALREADY_DEREGISTERED）。"""
        self.ensure_open()
        return handle.deregister()

    # —— FR-3 发现（委托 discovery 模块） ——

    def list_services(self) -> list[str]:
        """服务名列表（GET /api/v1/registry/services；读操作重试策略）。"""
        self.ensure_open()
        return list_services(self)

    def list_instances(self, service: str, healthy_only: bool) -> list[InstanceView]:
        """实例列表（healthy_only=True 走服务端 ?healthy=true 过滤）。"""
        self.ensure_open()
        return list_instances_raw(self, service, healthy_only)

    def list_instances_cached(self, service: str, healthy_only: bool) -> Snapshot[list]:
        """带缓存的实例列表（需启用 snapshot_cache；降级读带标识）。"""
        self.ensure_open()
        return list_instances_cached(self, service, healthy_only)

    def refresh_instances(self, service: str, healthy_only: bool) -> list[InstanceView]:
        """显式刷新缓存（强制 live 拉取并更新快照）。"""
        self.ensure_open()
        return refresh_instances(self, service, healthy_only)

    # —— FR-4 订阅（委托 watch 模块） ——

    def watch(self, callback: WatchCallback | None = None) -> WatchHandle:
        """新建 watch 会话（单长轮询守护线程；handle.on_change 注册回调）。"""
        self.ensure_open()
        return watch_start(self, callback)

    # —— FR-5 配置（委托 configcenter 模块） ——

    def get_config(self, namespace: str) -> dict[str, Any]:
        """namespace 整读（GET /api/v1/config/{ns}；JSON 值原样保真）。"""
        self.ensure_open()
        return get_config(self, namespace)

    def get_config_key(self, namespace: str, key: str) -> Any:
        """单键读取（GET /api/v1/config/{ns}/{key}）。"""
        self.ensure_open()
        return get_config_key(self, namespace, key)

    def config_poll(
        self, namespace: str, interval_ms: int, callback: ConfigPollCallback
    ) -> PollHandle:
        """配置轮询 helper（首次立即回调；值与上次不同才再回调；interval_ms > 0）。"""
        self.ensure_open()  # 同步校验（句柄形态 API，校验失败同步抛出）
        return config_poll(self, namespace, interval_ms, callback)

    # —— FR-6 mesh（委托 mesh 模块） ——

    def invoke(self, req: MeshRequest) -> MeshResponse:
        """mesh 数据面便捷调用（服务名 → URL；非 2xx 归结构化错误；默认不重试）。"""
        self.ensure_open()
        return invoke(self, req)

    # —— NFR-3 统一优雅退出 ——

    def close(self) -> None:
        """关停所有后台任务（心跳/watch/poll；幂等；有界等待 5s），随后对仍注册中的实例做
        尽力而为兜底注销（限时 2s/实例，结果仅记 E7）。规格明示：兜底不保证成功，
        显式 deregister 是主 API；未注销退出由 registry TTL 剔除兜底。
        close 后所有 API 抛 KindClosed。
        """
        if self._closed.is_set():
            return
        self._closed.set()
        with self._threads_mu:
            threads = list(self._background_threads)
            self._background_threads.clear()
        join_deadline = time.monotonic() + 5.0
        for t in threads:
            if t.is_alive():
                remain = max(join_deadline - time.monotonic(), 0.01)
                t.join(timeout=remain)
        # 尽力而为兜底注销（E7；与 Rust Drop 兜底同口径：限时 2s、不阻塞退出、不保证成功）。
        with self._mu:
            handles = list(self._live_handles.values())
            self._live_handles.clear()
        for h in handles:
            if not h.mark_auto_deregistering():
                continue
            url = (f"{self.settings.registry_endpoint}"
                   f"/api/v1/registry/services/{h.service}/instances/{h.id}")
            detail = "ok"
            try:
                self.do_ok("DELETE", url, InjectTarget.REGISTRY, "auto_deregister",
                           self.settings.retry_write, timeout_s=2.0)
            except VeloxError as err:
                detail = f"failed: {err.describe()}"
            self.emit(ClientEvent.AUTO_DEREGISTER_TRIGGERED,
                      f"service={h.service} id={h.id} result={detail}")

    # —— 传输层（注入点单一出口 + 重试 + 错误归一；AC-8② / 语义规格 §2.2-§2.4） ——

    def _build_headers(
        self,
        target: InjectTarget,
        operation: str,
        explicit: dict[str, str] | None,
        has_body: bool,
    ) -> dict[str, str]:
        headers: dict[str, str] = {}
        for name, value in self.settings.default_headers:
            headers[name] = value
        if explicit:
            headers.update(explicit)
        with self._mu:
            injector = self._injector
        if injector is not None:
            injector(InjectContext(target=target, operation=operation), headers)
        if has_body and "Content-Type" not in headers and "content-type" not in headers:
            # JSON 请求体必须带 content-type（真实 registry 的 axum Json 提取器按 content-type 判定）。
            headers["Content-Type"] = "application/json"
        return headers

    def _fetch_once(
        self,
        method: str,
        url: str,
        target: InjectTarget,
        operation: str,
        explicit: dict[str, str] | None,
        body: bytes | None,
        timeout_s: float,
    ) -> tuple[int, dict[str, str], str]:
        headers = self._build_headers(target, operation, explicit, body is not None)
        try:
            resp = self._http.request(method, url, headers=headers, content=body,
                                      timeout=timeout_s)
        except httpx.HTTPError as err:
            raise VeloxError.transport_error(classify_transport_error(err), url) from err
        resp_headers = {k: v for k, v in resp.headers.items()}
        return resp.status_code, resp_headers, resp.text

    def execute_with_retry(
        self,
        method: str,
        url: str,
        target: InjectTarget,
        operation: str,
        explicit: dict[str, str] | None,
        body: bytes | None,
        policy,
        timeout_s: float,
    ) -> tuple[int, dict[str, str], str]:
        """SPI：带重试的执行（语义规格 §2.2/§2.3 冻结循环；非 2xx 可重试类别在传输层消化）。"""
        attempt = 1
        while True:
            try:
                status, headers, text = self._fetch_once(
                    method, url, target, operation, explicit, body,
                    timeout_s if timeout_s > 0 else self.settings.request_timeout_ms / 1000)
            except VeloxError as verr:
                if not verr.is_retryable() or attempt >= max(policy.max_attempts, 1):
                    raise
                if not self._backoff(policy.delay_ms(attempt)):
                    raise VeloxError.transport_error(TransportKind.OTHER, url) from verr
                attempt += 1
                continue
            if 200 <= status < 300:
                return status, headers, text
            verr = normalize_error(status, text)
            if not verr.is_retryable() or attempt >= max(policy.max_attempts, 1):
                return status, headers, text
            if not self._backoff(policy.delay_ms(attempt)):
                raise VeloxError.transport_error(TransportKind.OTHER, url)
            attempt += 1

    def _backoff(self, ms: float) -> bool:
        """退避等待（stop/close 即中断；返回是否完整睡完）。"""
        end = time.monotonic() + ms / 1000
        while not self._closed.is_set():
            remain = end - time.monotonic()
            if remain <= 0:
                return True
            time.sleep(min(remain, 0.05))
        return False

    def do_json(
        self,
        method: str,
        url: str,
        target: InjectTarget,
        operation: str,
        body: Any,
        policy,
    ) -> Any:
        """SPI：发送并解析 JSON 响应（2xx；语义规格 §2.4）。"""
        raw: bytes | None = None
        if body is not None:
            raw = json.dumps(body, separators=(",", ":")).encode("utf-8")
        status, _headers, text = self.execute_with_retry(method, url, target, operation,
                                                         None, raw, policy, 0)
        if not (200 <= status < 300):
            raise normalize_error(status, text)
        if not text.strip():
            return {}
        try:
            return json.loads(text)
        except ValueError as err:
            raise VeloxError.unknown_response(
                status, f"invalid JSON response: {text[:120]}") from err

    def do_ok(
        self,
        method: str,
        url: str,
        target: InjectTarget,
        operation: str,
        policy,
        timeout_s: float = 0,
    ) -> None:
        """SPI：发送并断言成功（{"ok":true} 类响应）。"""
        status, _headers, text = self.execute_with_retry(method, url, target, operation,
                                                         None, None, policy, timeout_s)
        if not (200 <= status < 300):
            raise normalize_error(status, text)


def create_client(**options: Any) -> VeloxClient:
    """createClient 等价便捷构造（VeloxClient(**options) 同义）。"""
    return VeloxClient(**options)
