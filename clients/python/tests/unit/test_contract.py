"""错误归一与重试行为（S8/AC-7/AC-5② 口径；httpx.MockTransport，零网络依赖）。"""
import json

import httpx
import pytest

from velox_client import (
    ClientEvent,
    ErrorKind,
    TransportKind,
    VeloxClient,
    VeloxError,
    register_request,
)
from conftest import fast_read

SVC_LIST_PATH = "/api/v1/registry/services"


def test_stable_code_passthrough(core):
    cases = [
        (400, {"code": "invalid_parameter", "message": "bad request"}, "invalid_parameter"),
        (404, {"code": "instance_not_found", "message": "no such instance"}, "instance_not_found"),
        (404, {"code": "service_not_found", "message": "no such service"}, "service_not_found"),
        (404, {"code": "config_not_found", "message": "missing"}, "config_not_found"),
        (429, {"code": "too_many_requests", "message": "limited"}, "too_many_requests"),
        (500, {"code": "persist_failed", "message": "disk"}, "persist_failed"),
    ]
    for status, body, code in cases:
        payload = json.dumps(body)
        core.route(SVC_LIST_PATH,
                   lambda m, b, h, s=status, p=payload: httpx.Response(s, content=p))
        c = __import__("conftest").make_client(core)
        with pytest.raises(VeloxError) as exc:
            c.list_services()
        assert exc.value.kind is ErrorKind.API
        assert exc.value.code == code
        assert exc.value.status == status
        c.close()
        core.requests.clear()


def test_unknown_response(core):
    for body in ("<html>oops</html>", '{"message":"no code field"}', "42", "null"):
        core.route(SVC_LIST_PATH,
                   lambda m, b, h, s=502, p=body: httpx.Response(s, content=p))
        c = __import__("conftest").make_client(core)
        with pytest.raises(VeloxError) as exc:
            c.list_services()
        assert exc.value.kind is ErrorKind.UNKNOWN_RESPONSE
        assert exc.value.status == 502
        c.close()
        core.requests.clear()


def test_retry_429_then_success(core):
    hits = {"n": 0}

    def handler(m, b, h):
        hits["n"] += 1
        if hits["n"] <= 2:
            return httpx.Response(429, content='{"code":"too_many_requests","message":"limited"}')
        return httpx.Response(200, content='{"greeting":"hi"}')

    core.route("/api/v1/config/app", handler)
    c = __import__("conftest").make_client(
        core, retry_read=type(fast_read())(max_attempts=5, base_delay_ms=1,
                                           max_delay_ms=2, jitter=False))
    try:
        vals = c.get_config("app")
        assert vals["greeting"] == "hi"
        assert hits["n"] == 3, "两次 429 退避后第三次成功"
    finally:
        c.close()


def test_retry_exhausted(core):
    hits = {"n": 0}

    def handler(m, b, h):
        hits["n"] += 1
        return httpx.Response(503, content='{"code":"storage_internal_error","message":"down"}')

    core.route(SVC_LIST_PATH, handler)
    c = __import__("conftest").make_client(
        core, retry_read=type(fast_read())(max_attempts=5, base_delay_ms=1,
                                           max_delay_ms=2, jitter=False))
    try:
        with pytest.raises(VeloxError) as exc:
            c.list_services()
        assert exc.value.code == "storage_internal_error"
        assert hits["n"] == 5, "读默认 max_attempts=5"
    finally:
        c.close()


def test_no_retry_on_business_4xx(core):
    hits = {"n": 0}

    def handler(m, b, h):
        hits["n"] += 1
        return httpx.Response(404, content='{"code":"config_not_found","message":"missing"}')

    core.route("/api/v1/config/nope", handler)
    c = __import__("conftest").make_client(
        core, retry_read=type(fast_read())(max_attempts=5, base_delay_ms=1,
                                           max_delay_ms=2, jitter=False))
    try:
        with pytest.raises(VeloxError) as exc:
            c.get_config("nope")
        assert exc.value.code == "config_not_found"
        assert hits["n"] == 1, "不可重试类别立即返回"
    finally:
        c.close()


def test_write_fail_fast(core):
    hits = {"n": 0}

    def handler(m, b, h):
        hits["n"] += 1
        return httpx.Response(500, content='{"code":"persist_failed","message":"down"}')

    core.route("/api/v1/registry/services/demo/instances", handler)
    c = __import__("conftest").make_client(core)
    logger = __import__("conftest").RecordingLogger()
    c.set_logger(logger)
    try:
        with pytest.raises(VeloxError) as exc:
            c.register(register_request("demo", "127.0.0.1", 9100))
        assert exc.value.code == "persist_failed"
        assert hits["n"] == 1, "写默认不重试"
        assert logger.has(ClientEvent.REGISTER_FAILED.value)
        assert logger.has(ClientEvent.WRITE_FAIL_FAST.value)
    finally:
        c.close()


def test_closed_client(core):
    core.route(SVC_LIST_PATH, lambda m, b, h: httpx.Response(200, content="[]"))
    c = __import__("conftest").make_client(core)
    c.close()
    c.close()  # 幂等
    with pytest.raises(VeloxError) as exc:
        c.list_services()
    assert exc.value.kind is ErrorKind.CLOSED


def test_register_request_body_shape(core):
    seen = {}

    def handler(m, b, h):
        seen["body"] = b
        seen["content_type"] = h.get("content-type", "")
        return httpx.Response(200, content='{"id":"id-1"}')

    core.route("/api/v1/registry/services/demo/instances", handler)
    c = __import__("conftest").make_client(core)
    try:
        h = c.register(register_request("demo", "127.0.0.1", 9100))
        assert h.id == "id-1"
        assert h.service == "demo"
    finally:
        c.close()
    parsed = json.loads(seen["body"])
    assert parsed["address"] == "127.0.0.1"
    assert parsed["port"] == 9100
    assert parsed["metadata"] == {}, "空 map 须为 {} 而非 null"
    assert seen["content_type"] == "application/json", "axum Json 提取器必需"


def test_header_injection_covers_all_targets(core):
    from velox_client import MeshRequest

    targets = []

    def inject(ctx, headers):
        targets.append(f"{ctx.target.value}/{ctx.operation}")
        headers["x-injected"] = "yes"

    def svc_handler(m, b, h):
        assert h.get("x-injected") == "yes", "注入必须覆盖全部出站请求"
        return httpx.Response(200, content="[]")

    def cfg_handler(m, b, h):
        assert h.get("x-injected") == "yes"
        return httpx.Response(200, content='{"k":1}')

    def mesh_handler(m, b, h):
        assert h.get("x-injected") == "yes"
        return httpx.Response(200, content='"pong"')

    core.route(SVC_LIST_PATH, svc_handler)
    core.route("/api/v1/config/app", cfg_handler)
    core.route("/proxy/svc", mesh_handler)
    c = __import__("conftest").make_client(core)
    try:
        c.set_header_injector(inject)
        c.list_services()
        c.get_config("app")
        resp = c.invoke(MeshRequest(service="svc"))
        assert resp.status == 200
    finally:
        c.close()
    for want in ("registry/list_services", "config/get_config", "mesh/mesh_invoke"):
        assert want in targets, f"missing {want} in {targets}"


def test_no_injection_by_default_and_default_headers(core):
    injected = {"n": 0}
    tenant = {"n": 0}

    def handler(m, b, h):
        if h.get("x-injected") is not None:
            injected["n"] += 1
        if h.get("x-tenant") == "acme":
            tenant["n"] += 1
        return httpx.Response(200, content="[]")

    core.route(SVC_LIST_PATH, handler)
    c = __import__("conftest").make_client(core, default_headers=[("x-tenant", "acme")])
    try:
        c.list_services()
        assert injected["n"] == 0, "默认零注入"
        assert tenant["n"] == 1, "默认 header 生效"
    finally:
        c.close()


def _closed_port():
    """占用后立即关闭的端口；并用裸 socket 复核确实拒绝连接（防系统瞬时复用）。"""
    import socket

    for _ in range(5):
        s = socket.socket()
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
        s.close()
        probe = socket.socket()
        probe.settimeout(0.5)
        try:
            probe.connect(("127.0.0.1", port))
            # 连接成功 = 端口被其他进程抢占，换一个
        except OSError:
            return port
        finally:
            probe.close()
    raise RuntimeError("no free refused port found")


def test_transport_classification_connection_refused():
    # 占用后立即关闭且已复核拒绝的端口：dial 必然连接拒绝。
    # trust_env=False：绕过环境代理（本机代理会把不可达目标变成 503，破坏传输层分类断言）。
    import httpx as _httpx

    port = _closed_port()
    c = VeloxClient(registry_endpoint=f"http://127.0.0.1:{port}",
                    _transport=_httpx.HTTPTransport(trust_env=False))
    try:
        with pytest.raises(VeloxError) as exc:
            c.list_services()
        assert exc.value.kind is ErrorKind.TRANSPORT
        assert exc.value.transport in (TransportKind.CONNECTION_REFUSED, TransportKind.OTHER)
    finally:
        c.close()
