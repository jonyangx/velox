"""子系统级隔离 E2E 本地回环 Mock Server 集合（仅使用标准库 http.server）。

全部绑定 ``("127.0.0.1", 0)`` 并运行于守护线程，走真实 TCP/HTTP 网络栈（BRD-006 C3/C4）；
路径、状态码、snake_case JSON 字段及 ``{"code","message"}`` 错误响应严格对齐
``velox-mono/docs/subsystems.md`` 与 ``velox-mono/docs/specs/003-velox-client/semantic-spec.md``
（BRD-006 C7）。
"""
from __future__ import annotations

import copy
import json
import threading
import time
import uuid
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any
from urllib.parse import parse_qs, unquote, urlsplit


class _DaemonThreadingHTTPServer(ThreadingHTTPServer):
    """允许守护工作线程与端口复用，确保测试清理阶段快速无阻塞关闭。"""

    daemon_threads = True
    allow_reuse_address = True


@dataclass(frozen=True)
class RecordedRequest:
    """Mock Server 记录的单条 HTTP 请求快照。"""

    method: str
    path: str
    query: str
    headers: dict[str, str]
    body: bytes


@dataclass
class MockInstance:
    """与 velox-registry InstanceView 严格对齐的实例模型。"""

    id: str
    service: str
    address: str
    port: int
    metadata: dict[str, str] = field(default_factory=dict)
    seconds_since_heartbeat: int = 0
    healthy: bool = True

    @classmethod
    def healthy_instance(
        cls,
        service: str,
        address: str,
        port: int,
        metadata: dict[str, str] | None = None,
    ) -> "MockInstance":
        """构造健康实例（自动分配 UUID）。"""
        return cls(
            id=str(uuid.uuid4()),
            service=service,
            address=address,
            port=port,
            metadata=dict(metadata) if metadata else {},
            seconds_since_heartbeat=0,
            healthy=True,
        )

    def to_dict(self) -> dict[str, Any]:
        """序列化为契约 snake_case JSON 字典。"""
        return {
            "id": self.id,
            "service": self.service,
            "address": self.address,
            "port": self.port,
            "metadata": dict(self.metadata),
            "seconds_since_heartbeat": self.seconds_since_heartbeat,
            "healthy": self.healthy,
        }


@dataclass
class MockResponseSpec:
    """MockMesh 可编排的响应规格。"""

    status: int = 200
    content_type: str = "application/json"
    body: str = '{"ok":true}'
    delay_s: float = 0.0


def _read_request_body(handler: BaseHTTPRequestHandler) -> bytes:
    """按 Content-Length 读取请求体（缺省或非法长度返回空字节串）。"""
    raw_len = handler.headers.get("Content-Length")
    if not raw_len:
        return b""
    try:
        length = int(raw_len)
    except ValueError:
        return b""
    if length <= 0:
        return b""
    return handler.rfile.read(length)


def _lowercase_headers(handler: BaseHTTPRequestHandler) -> dict[str, str]:
    """收集请求头并统一小写键名，便于测试大小写无关断言。"""
    return {k.lower(): v for k, v in handler.headers.items()}


def _send_bytes(
    handler: BaseHTTPRequestHandler,
    status: int,
    content_type: str,
    payload: bytes,
    extra_headers: dict[str, str] | None = None,
) -> None:
    """写出 HTTP 响应并吞掉客户端提前断开引发的管道异常。"""
    try:
        handler.send_response(status)
        handler.send_header("Content-Type", content_type)
        handler.send_header("Content-Length", str(len(payload)))
        if extra_headers:
            for k, v in extra_headers.items():
                handler.send_header(k, v)
        handler.end_headers()
        if payload:
            handler.wfile.write(payload)
    except (BrokenPipeError, ConnectionResetError, OSError):
        pass


def _send_json(
    handler: BaseHTTPRequestHandler,
    status: int,
    data: Any,
    extra_headers: dict[str, str] | None = None,
) -> None:
    """序列化 JSON 并写出 HTTP 响应。"""
    raw = json.dumps(data, separators=(",", ":")).encode("utf-8")
    _send_bytes(handler, status, "application/json", raw, extra_headers=extra_headers)


def _send_error(
    handler: BaseHTTPRequestHandler,
    status: int,
    code: str,
    message: str,
    extra_headers: dict[str, str] | None = None,
) -> None:
    """按 velox 统一错误契约写出 ``{"code","message"}`` 响应（BRD C7）。"""
    _send_json(handler, status, {"code": code, "message": message}, extra_headers=extra_headers)


# ============================================================================
# 1. MockRegistry
# ============================================================================


class MockRegistry:
    """本地回环 Mock Registry Server（覆盖注册/心跳/注销/服务发现/watch 与故障注入）。"""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._cond = threading.Condition(self._lock)
        self._closed = False
        self._version = 0
        self._services: dict[str, list[MockInstance]] = {}
        self._unavailable = False
        self._heartbeat_404 = False
        self._persist_failed = False
        self._requests: list[RecordedRequest] = []

        mock = self

        class _RegistryHandler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                # 静默访问日志，避免污染 pytest 输出
                return None

            def do_GET(self) -> None:  # noqa: N802
                mock._handle(self, "GET")

            def do_POST(self) -> None:  # noqa: N802
                mock._handle(self, "POST")

            def do_PUT(self) -> None:  # noqa: N802
                mock._handle(self, "PUT")

            def do_DELETE(self) -> None:  # noqa: N802
                mock._handle(self, "DELETE")

        self._server = _DaemonThreadingHTTPServer(("127.0.0.1", 0), _RegistryHandler)
        self.port: int = self._server.server_address[1]
        self.base_url: str = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(
            target=self._server.serve_forever,
            kwargs={"poll_interval": 0.05},
            daemon=True,
            name=f"mock-registry-{self.port}",
        )
        self._thread.start()

    def __enter__(self) -> "MockRegistry":
        return self

    def __exit__(self, *args: Any) -> None:
        self.close()

    # —— 状态编排与故障注入 ——

    def set_services(self, services: dict[str, list[MockInstance]]) -> int:
        """整体替换服务快照并推进 version（唤醒全部挂起中的 watch）。"""
        with self._cond:
            self._services = {
                name: [copy.deepcopy(inst) for inst in insts]
                for name, insts in services.items()
                if insts
            }
            self._version += 1
            ver = self._version
            self._cond.notify_all()
            return ver

    def set_service_instances(self, service: str, instances: list[MockInstance]) -> int:
        """更新单个服务的实例列表并推进 version（空列表移除该服务）。"""
        with self._cond:
            if instances:
                self._services[service] = [copy.deepcopy(inst) for inst in instances]
            else:
                self._services.pop(service, None)
            self._version += 1
            ver = self._version
            self._cond.notify_all()
            return ver

    def set_unavailable(self, unavailable: bool) -> None:
        """切换控制面整体不可用故障（503 service_unavailable）。"""
        with self._cond:
            self._unavailable = unavailable

    def set_heartbeat_404(self, enabled: bool) -> None:
        """切换心跳 404 instance_not_found 故障。"""
        with self._cond:
            self._heartbeat_404 = enabled

    def set_persist_failed(self, enabled: bool) -> None:
        """切换注册/注销写穿落盘失败故障（500 persist_failed）。"""
        with self._cond:
            self._persist_failed = enabled

    def request_count(self) -> int:
        with self._lock:
            return len(self._requests)

    def recorded_requests(self) -> list[RecordedRequest]:
        with self._lock:
            return list(self._requests)

    def close(self) -> None:
        """唤醒所有挂起 watch，关停并释放监听套接字。"""
        with self._cond:
            if self._closed:
                return
            self._closed = True
            self._cond.notify_all()
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=2.0)

    # —— 路由分发 ——

    def _snapshot_services_locked(self) -> dict[str, list[dict[str, Any]]]:
        return {
            name: [inst.to_dict() for inst in insts]
            for name, insts in sorted(self._services.items())
        }

    def _handle(self, handler: BaseHTTPRequestHandler, method: str) -> None:
        parsed = urlsplit(handler.path)
        path = parsed.path
        query = parsed.query
        body = _read_request_body(handler)
        headers = _lowercase_headers(handler)

        with self._lock:
            self._requests.append(
                RecordedRequest(
                    method=method,
                    path=path,
                    query=query,
                    headers=headers,
                    body=body,
                )
            )
            unavailable = self._unavailable

        if unavailable:
            _send_error(handler, 503, "service_unavailable", "mock registry unavailable")
            return

        if method == "GET" and path == "/healthz":
            _send_json(handler, 200, {"status": "ok", "service": "velox-registry"})
            return

        if method == "GET" and path == "/api/v1/registry/services":
            with self._lock:
                names = sorted(self._services.keys())
            _send_json(handler, 200, names)
            return

        if method == "GET" and path == "/api/v1/registry/watch":
            self._handle_watch(handler, query)
            return

        prefix = "/api/v1/registry/services/"
        if path.startswith(prefix):
            rest = path[len(prefix):]
            parts = [unquote(seg) for seg in rest.split("/") if seg != ""]
            # POST/GET /api/v1/registry/services/{name}/instances
            if len(parts) == 2 and parts[1] == "instances":
                service = parts[0]
                if method == "POST":
                    self._handle_register(handler, service, body)
                    return
                if method == "GET":
                    self._handle_list_instances(handler, service, query)
                    return
            # PUT /api/v1/registry/services/{name}/instances/{id}/heartbeat
            if len(parts) == 4 and parts[1] == "instances" and parts[3] == "heartbeat":
                if method == "PUT":
                    self._handle_heartbeat(handler, parts[0], parts[2])
                    return
            # DELETE /api/v1/registry/services/{name}/instances/{id}
            if len(parts) == 3 and parts[1] == "instances":
                if method == "DELETE":
                    self._handle_deregister(handler, parts[0], parts[2])
                    return

        _send_error(handler, 404, "not_found", f"unknown registry path: {method} {path}")

    def _handle_register(
        self, handler: BaseHTTPRequestHandler, service: str, body: bytes
    ) -> None:
        try:
            payload = json.loads(body.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as err:
            _send_error(handler, 400, "invalid_parameter", f"invalid json body: {err}")
            return
        if not isinstance(payload, dict) or "address" not in payload or "port" not in payload:
            _send_error(handler, 400, "invalid_parameter", "missing address or port")
            return
        raw_meta = payload.get("metadata") or {}
        metadata = {str(k): str(v) for k, v in raw_meta.items()} if isinstance(raw_meta, dict) else {}

        with self._cond:
            if self._persist_failed:
                persist_failed = True
                inst_dict = None
            else:
                persist_failed = False
                inst = MockInstance(
                    id=str(uuid.uuid4()),
                    service=service,
                    address=str(payload["address"]),
                    port=int(payload["port"]),
                    metadata=metadata,
                    seconds_since_heartbeat=0,
                    healthy=True,
                )
                self._services.setdefault(service, []).append(inst)
                self._version += 1
                inst_dict = inst.to_dict()
                self._cond.notify_all()

        if persist_failed:
            _send_error(handler, 500, "persist_failed", "mock persist failure")
            return
        _send_json(handler, 200, inst_dict)

    def _handle_list_instances(
        self, handler: BaseHTTPRequestHandler, service: str, query: str
    ) -> None:
        qs = parse_qs(query)
        healthy_param = (qs.get("healthy") or [""])[0].lower()
        healthy_only = healthy_param == "true"

        with self._lock:
            insts = self._services.get(service)
            if insts is None:
                found = None
            else:
                filtered = [i for i in insts if (not healthy_only or i.healthy)]
                found = [i.to_dict() for i in filtered]

        if found is None:
            _send_error(handler, 404, "service_not_found", f"service '{service}' not found")
            return
        _send_json(handler, 200, found)

    def _handle_heartbeat(
        self, handler: BaseHTTPRequestHandler, service: str, instance_id: str
    ) -> None:
        with self._lock:
            if self._heartbeat_404:
                found = False
            else:
                found = False
                for inst in self._services.get(service, []):
                    if inst.id == instance_id:
                        inst.seconds_since_heartbeat = 0
                        inst.healthy = True
                        found = True
                        break
        if not found:
            _send_error(
                handler,
                404,
                "instance_not_found",
                f"instance '{instance_id}' not found in service '{service}'",
            )
            return
        _send_json(handler, 200, {"ok": True})

    def _handle_deregister(
        self, handler: BaseHTTPRequestHandler, service: str, instance_id: str
    ) -> None:
        with self._cond:
            if self._persist_failed:
                persist_failed = True
                removed = False
            else:
                persist_failed = False
                insts = self._services.get(service)
                removed = False
                if insts is not None:
                    before = len(insts)
                    remaining = [i for i in insts if i.id != instance_id]
                    removed = len(remaining) != before
                    if remaining:
                        self._services[service] = remaining
                    else:
                        self._services.pop(service, None)
                if removed:
                    self._version += 1
                    self._cond.notify_all()

        if persist_failed:
            _send_error(handler, 500, "persist_failed", "mock persist failure")
            return
        if not removed:
            _send_error(
                handler,
                404,
                "instance_not_found",
                f"instance '{instance_id}' not found in service '{service}'",
            )
            return
        _send_json(handler, 200, {"ok": True})

    def _handle_watch(self, handler: BaseHTTPRequestHandler, query: str) -> None:
        qs = parse_qs(query)
        raw_timeout = (qs.get("timeout_secs") or [None])[0]
        if raw_timeout is None:
            timeout_secs = 30
        else:
            try:
                timeout_secs = int(raw_timeout)
            except ValueError:
                _send_error(handler, 400, "invalid_parameter", f"invalid timeout_secs={raw_timeout}")
                return
            if timeout_secs < 1 or timeout_secs > 300:
                _send_error(handler, 400, "invalid_parameter", f"invalid timeout_secs={timeout_secs}")
                return

        raw_index = (qs.get("index") or [None])[0]
        req_index: int | None
        if raw_index is None:
            req_index = None
        else:
            try:
                req_index = int(raw_index)
            except ValueError:
                _send_error(handler, 400, "invalid_parameter", f"invalid index={raw_index}")
                return

        with self._cond:
            if req_index is not None and req_index == self._version:
                deadline = time.monotonic() + float(timeout_secs)
                while not self._closed and self._version == req_index:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        break
                    self._cond.wait(timeout=remaining)
            ver = self._version
            snapshot = self._snapshot_services_locked()

        _send_json(handler, 200, {"index": ver, "services": snapshot})


# ============================================================================
# 2. MockConfig
# ============================================================================


class MockConfig:
    """本地回环 Mock Config Server（覆盖整读/单键、404 与可控次数 429 限流序列）。"""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._closed = False
        self._data: dict[str, dict[str, Any]] = {}
        self._fail_429_remaining = 0
        self._requests: list[RecordedRequest] = []

        mock = self

        class _ConfigHandler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                return None

            def do_GET(self) -> None:  # noqa: N802
                mock._handle(self, "GET")

        self._server = _DaemonThreadingHTTPServer(("127.0.0.1", 0), _ConfigHandler)
        self.port: int = self._server.server_address[1]
        self.base_url: str = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(
            target=self._server.serve_forever,
            kwargs={"poll_interval": 0.05},
            daemon=True,
            name=f"mock-config-{self.port}",
        )
        self._thread.start()

    def __enter__(self) -> "MockConfig":
        return self

    def __exit__(self, *args: Any) -> None:
        self.close()

    def set_value(self, namespace: str, key: str, value: Any) -> None:
        """设置指定 namespace/key 的配置值（JSON 原样保存）。"""
        with self._lock:
            self._data.setdefault(namespace, {})[key] = copy.deepcopy(value)

    def fail_next_429(self, n: int) -> None:
        """令后续 n 次配置业务请求返回 429 too_many_requests（含 Retry-After: 1）。"""
        with self._lock:
            self._fail_429_remaining = max(0, int(n))

    def request_count(self) -> int:
        with self._lock:
            return len(self._requests)

    def recorded_requests(self) -> list[RecordedRequest]:
        with self._lock:
            return list(self._requests)

    def close(self) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=2.0)

    def _handle(self, handler: BaseHTTPRequestHandler, method: str) -> None:
        parsed = urlsplit(handler.path)
        path = parsed.path
        query = parsed.query
        body = _read_request_body(handler)
        headers = _lowercase_headers(handler)

        with self._lock:
            self._requests.append(
                RecordedRequest(
                    method=method,
                    path=path,
                    query=query,
                    headers=headers,
                    body=body,
                )
            )

        if path == "/healthz":
            _send_json(handler, 200, {"status": "ok", "service": "velox-config"})
            return

        prefix = "/api/v1/config/"
        if not path.startswith(prefix):
            _send_error(handler, 404, "not_found", f"unknown config path: {method} {path}")
            return

        with self._lock:
            if self._fail_429_remaining > 0:
                self._fail_429_remaining -= 1
                hit_429 = True
            else:
                hit_429 = False

        if hit_429:
            _send_error(
                handler,
                429,
                "too_many_requests",
                "mock config rate limit exceeded",
                extra_headers={"Retry-After": "1"},
            )
            return

        rest = path[len(prefix):]
        parts = [unquote(seg) for seg in rest.split("/") if seg != ""]
        if len(parts) == 1:
            ns = parts[0]
            with self._lock:
                ns_map = copy.deepcopy(self._data.get(ns))
            if ns_map is None:
                _send_error(
                    handler,
                    404,
                    "config_not_found",
                    f"config '*' not found in namespace '{ns}'",
                )
                return
            _send_json(handler, 200, ns_map)
            return

        if len(parts) == 2:
            ns, key = parts[0], parts[1]
            with self._lock:
                ns_map = self._data.get(ns)
                found = ns_map is not None and key in ns_map
                val = copy.deepcopy(ns_map[key]) if found and ns_map is not None else None
            if not found:
                _send_error(
                    handler,
                    404,
                    "config_not_found",
                    f"config '{key}' not found in namespace '{ns}'",
                )
                return
            _send_json(handler, 200, val)
            return

        _send_error(handler, 404, "not_found", f"unknown config path: {method} {path}")


# ============================================================================
# 3. MockMesh
# ============================================================================


class MockMesh:
    """本地回环 Mock Mesh Server（覆盖 /proxy/{service}[/*] 响应编排、延迟与请求记录）。"""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._closed = False
        self._stop_event = threading.Event()
        self._default_response = MockResponseSpec()
        self._per_service: dict[str, MockResponseSpec] = {}
        self._requests: list[RecordedRequest] = []

        mock = self

        class _MeshHandler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                return None

            def do_GET(self) -> None:  # noqa: N802
                mock._handle(self, "GET")

            def do_POST(self) -> None:  # noqa: N802
                mock._handle(self, "POST")

            def do_PUT(self) -> None:  # noqa: N802
                mock._handle(self, "PUT")

            def do_DELETE(self) -> None:  # noqa: N802
                mock._handle(self, "DELETE")

        self._server = _DaemonThreadingHTTPServer(("127.0.0.1", 0), _MeshHandler)
        self.port: int = self._server.server_address[1]
        self.base_url: str = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(
            target=self._server.serve_forever,
            kwargs={"poll_interval": 0.05},
            daemon=True,
            name=f"mock-mesh-{self.port}",
        )
        self._thread.start()

    def __enter__(self) -> "MockMesh":
        return self

    def __exit__(self, *args: Any) -> None:
        self.close()

    def set_default_response(self, spec: MockResponseSpec) -> None:
        """设置未单独配置服务时的默认响应。"""
        with self._lock:
            self._default_response = copy.copy(spec)

    def set_service_response(self, service: str, spec: MockResponseSpec) -> None:
        """设置指定服务名的定制响应（状态码/Content-Type/响应体/延迟）。"""
        with self._lock:
            self._per_service[service] = copy.copy(spec)

    def request_count(self) -> int:
        with self._lock:
            return len(self._requests)

    def recorded_requests(self) -> list[RecordedRequest]:
        with self._lock:
            return list(self._requests)

    def close(self) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
        self._stop_event.set()
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=2.0)

    def _handle(self, handler: BaseHTTPRequestHandler, method: str) -> None:
        parsed = urlsplit(handler.path)
        path = parsed.path
        query = parsed.query
        body = _read_request_body(handler)
        headers = _lowercase_headers(handler)

        if method == "GET" and path == "/healthz":
            _send_json(handler, 200, {"status": "ok", "service": "velox-mesh"})
            return

        prefix = "/proxy/"
        if not path.startswith(prefix):
            _send_error(handler, 404, "not_found", f"unknown mesh path: {method} {path}")
            return

        rest = path[len(prefix):]
        service = unquote(rest.split("/", 1)[0])
        if not service:
            _send_error(handler, 404, "not_found", f"missing service in path: {path}")
            return

        with self._lock:
            self._requests.append(
                RecordedRequest(
                    method=method,
                    path=path,
                    query=query,
                    headers=headers,
                    body=body,
                )
            )
            spec = copy.copy(self._per_service.get(service, self._default_response))

        if spec.delay_s > 0:
            self._stop_event.wait(timeout=spec.delay_s)

        _send_bytes(handler, spec.status, spec.content_type, spec.body.encode("utf-8"))
