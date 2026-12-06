"""watch 四分支（S5/AC-4）、配置轮询（S6/AC-5）、mesh（S7/AC-6）、降级（S4/AC-9）单测。"""
import json
import time

import httpx
import pytest

from velox_client import (
    ClientEvent,
    ErrorKind,
    MeshRequest,
    VeloxClient,
    VeloxError,
    clamp_watch_timeout,
    deep_equal,
    mesh_url,
    should_notify,
    SnapshotCacheSetting,
)
from conftest import RecordingLogger, fast_read

WATCH = "/api/v1/registry/watch"
INSTANCE = "/api/v1/registry/services/svc/instances"


def make_client(core, **opts):
    opts.setdefault("retry_read", fast_read())
    return VeloxClient(**opts, _transport=core.transport())


def wait_for(cond, within_ms):
    deadline = time.monotonic() + within_ms / 1000
    while time.monotonic() < deadline:
        if cond():
            return
        time.sleep(0.02)
    pytest.fail(f"condition not met within {within_ms}ms")


def instance_json():
    return ('{"id":"i1","service":"svc","address":"127.0.0.1","port":9001,"metadata":{},'
            '"seconds_since_heartbeat":1,"healthy":true}')


class WatchScript:
    """场景脚本应答（fail/index），脚本耗尽后空转 spin index。"""

    def __init__(self, script, spin):
        self.requests = []
        self.script = script
        self.spin = spin

    def handler(self, m, b, h):
        time.sleep(0.12)  # 模拟长轮询挂起节奏（避免立即返回空转的热循环）
        self.requests.append(h.get("x-mock-query") or "")
        n = len(self.requests) - 1
        step = self.script[n] if n < len(self.script) else {"index": self.spin}
        if step.get("fail"):
            return httpx.Response(500, content='{"code":"persist_failed","message":"down"}')
        body = json.dumps({"index": step["index"],
                           "services": {"svc": [json.loads(instance_json())]}})
        return httpx.Response(200, content=body)


def test_watch_session_flow():
    core = type(__import__("conftest").MockCore())()
    mock = WatchScript([{"index": 1}, {"index": 2}], 2)
    core.route(WATCH, lambda m, b, h: mock.handler(m, b, h))
    c = make_client(core, watch_timeout_secs=1)
    try:
        got = []
        handle = c.watch(lambda e: got.append(e.index))
        wait_for(lambda: len(got) >= 2, 3000)
        time.sleep(0.7)  # 空转窗口
        assert got == [1, 2], f"空转 index=2 不再回调：{got}"
        assert len(mock.requests) >= 3, mock.requests
        assert mock.requests[0] == "timeout_secs=1"
        assert mock.requests[1] == "timeout_secs=1&index=1"
        assert mock.requests[2] == "timeout_secs=1&index=2"
        handle.stop()
    finally:
        c.close()


def test_watch_reconnect_from_cursor():
    core = type(__import__("conftest").MockCore())()
    mock = WatchScript([{"index": 1}, {"fail": True, "index": 0}, {"index": 2}], 2)
    core.route(WATCH, lambda m, b, h: mock.handler(m, b, h))
    c = make_client(core, watch_timeout_secs=1)
    try:
        logger = RecordingLogger()
        c.set_logger(logger)
        got = []
        c.watch(lambda e: got.append(e.index))
        wait_for(lambda: len(got) >= 2, 3000)
        assert logger.has(ClientEvent.WATCH_RECONNECT.value)
        assert mock.requests[2] == "timeout_secs=1&index=1", "失败恢复后从最后已知 index 续传"
        assert got == [1, 2]
    finally:
        c.close()


def test_watch_stop():
    core = type(__import__("conftest").MockCore())()
    mock = WatchScript([{"index": 1}], 1)
    core.route(WATCH, lambda m, b, h: mock.handler(m, b, h))
    c = make_client(core, watch_timeout_secs=1)
    try:
        handle = c.watch(lambda e: None)
        wait_for(lambda: len(mock.requests) >= 1, 1500)
        handle.stop()
        handle.stop()  # 幂等
        time.sleep(0.4)  # 在途一次收尾
        n = len(mock.requests)
        time.sleep(0.6)
        assert len(mock.requests) == n, "stop 后不应再有新请求"
    finally:
        c.close()


def test_get_config_and_key():
    core = type(__import__("conftest").MockCore())()
    core.route("/api/v1/config/app", lambda m, b, h: httpx.Response(
        200, content='{"str":"hello","num":42,"obj":{"a":1},"bool":true}'))
    core.route("/api/v1/config/app/num", lambda m, b, h: httpx.Response(200, content="42"))
    core.route("/api/v1/config/nope", lambda m, b, h: httpx.Response(
        404, content='{"code":"config_not_found","message":"missing"}'))
    c = make_client(core)
    try:
        vals = c.get_config("app")
        assert vals["str"] == "hello"
        assert vals["obj"] == {"a": 1}
        assert c.get_config_key("app", "num") == 42
        with pytest.raises(VeloxError) as exc:
            c.get_config("nope")
        assert exc.value.code == "config_not_found"
        with pytest.raises(VeloxError):
            c.get_config(" ")
        with pytest.raises(VeloxError):
            c.get_config_key("app", " ")
    finally:
        c.close()


def test_config_poll_first_immediate_and_change():
    core = type(__import__("conftest").MockCore())()
    version = {"v": 0}
    core.route("/api/v1/config/app", lambda m, b, h: httpx.Response(
        200, content=f'{{"v":{version["v"]}}}'))
    c = make_client(core)
    try:
        values = []
        handle = c.config_poll("app", 50, lambda ns, vals: values.append(vals["v"]))
        wait_for(lambda: len(values) >= 1, 1500)
        version["v"] = 1  # 值变化 → 下一轮触发回调
        wait_for(lambda: len(values) >= 2 and values[-1] == 1, 1500)
        time.sleep(0.2)
        last = values[-1]
        assert values.count(last) == 1, f"值不变不回调 {values}"
        handle.stop()
        handle.stop()  # 幂等
    finally:
        c.close()


def test_config_poll_interval_validation():
    core = type(__import__("conftest").MockCore())()
    c = make_client(core)
    try:
        with pytest.raises(VeloxError):
            c.config_poll("app", 0, lambda ns, v: None)
    finally:
        c.close()


def test_mesh_invoke_paths():
    core = type(__import__("conftest").MockCore())()
    counted = {"n": 0}
    core.route("/proxy/greeting", lambda m, b, h: httpx.Response(200, content='{"msg":"hi"}'))
    core.route("/proxy/veloxerr", lambda m, b, h: httpx.Response(
        502, content='{"code":"service_not_found","message":"no healthy"}'))
    core.route("/proxy/raw", lambda m, b, h: httpx.Response(503, content="upstream html crash"))
    core.route("/proxy/counted", lambda m, b, h: (
        counted.__setitem__("n", counted["n"] + 1),
        httpx.Response(500, content='{"code":"storage_internal_error","message":"down"}'))[1])
    c = make_client(core)
    try:
        resp = c.invoke(MeshRequest(service="greeting"))
        assert resp.status == 200
        assert resp.text == '{"msg":"hi"}'
        assert resp.json()["msg"] == "hi"
        with pytest.raises(VeloxError) as exc:
            c.invoke(MeshRequest(service="veloxerr"))
        assert exc.value.kind is ErrorKind.API
        assert exc.value.code == "service_not_found"
        assert exc.value.status == 502
        with pytest.raises(VeloxError) as exc2:
            c.invoke(MeshRequest(service="raw"))
        assert exc2.value.kind is ErrorKind.UNKNOWN_RESPONSE
        assert exc2.value.status == 503
        with pytest.raises(VeloxError):
            c.invoke(MeshRequest(service="counted"))
        assert counted["n"] == 1, "mesh 默认不重试"
        with pytest.raises(VeloxError):
            c.invoke(MeshRequest(service=""))
    finally:
        c.close()


def test_mesh_retry_configurable():
    core = type(__import__("conftest").MockCore())()
    hits = {"n": 0}

    def handler(m, b, h):
        hits["n"] += 1
        if hits["n"] <= 2:
            return httpx.Response(500, content='{"code":"storage_internal_error","message":"down"}')
        return httpx.Response(200, content="ok")

    core.route("/proxy/counted", handler)
    c = VeloxClient(mesh_endpoint="http://mock",
                    retry_mesh=type(fast_read())(max_attempts=3, base_delay_ms=1,
                                                 max_delay_ms=2, jitter=False),
                    _transport=core.transport())
    try:
        resp = c.invoke(MeshRequest(service="counted"))
        assert resp.status == 200
        assert hits["n"] == 3
    finally:
        c.close()


def test_snapshot_cache_hit_and_refresh():
    core = type(__import__("conftest").MockCore())()
    hits = {"n": 0}

    def handler(m, b, h):
        hits["n"] += 1
        return httpx.Response(200, content=f"[{instance_json()}]")

    core.route(INSTANCE, handler)
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    snapshot_cache=SnapshotCacheSetting(enabled=True, max_staleness_secs=30),
                    _transport=core.transport())
    try:
        first = c.list_instances_cached("svc", True)
        assert first.degraded is False
        assert len(first.data) == 1
        second = c.list_instances_cached("svc", True)
        assert second.degraded is False
        assert second.fetched_at_ms == first.fetched_at_ms, "二次读命中快照"
        assert hits["n"] == 1, "live 只打 1 次"
        c.refresh_instances("svc", True)
        assert hits["n"] == 2, "显式刷新强制 live"
    finally:
        c.close()


def test_degraded_read_with_e4():
    core = type(__import__("conftest").MockCore())()
    hits = {"n": 0}

    def handler(m, b, h):
        hits["n"] += 1
        if hits["n"] > 1:
            return httpx.Response(500, content='{"code":"persist_failed","message":"down"}')
        return httpx.Response(200, content=f"[{instance_json()}]")

    core.route(INSTANCE, handler)
    # max_staleness=0：仅「拉取时刻」内命中 → 第二次读必触发 live → live 失败 → 降级。
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    snapshot_cache=SnapshotCacheSetting(enabled=True, max_staleness_secs=0),
                    _transport=core.transport())
    try:
        logger = RecordingLogger()
        c.set_logger(logger)
        c.list_instances_cached("svc", True)
        time.sleep(0.01)  # 确保缓存条目年龄 > 0
        got = c.list_instances_cached("svc", True)
        assert got.degraded is True, "降级标识必须为 True"
        assert len(got.data) == 1
        assert logger.has(ClientEvent.DEGRADED_READ.value)
    finally:
        c.close()


def test_no_snapshot_and_cache_disabled():
    core = type(__import__("conftest").MockCore())()
    core.route(INSTANCE, lambda m, b, h: httpx.Response(
        500, content='{"code":"persist_failed","message":"down"}'))
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    snapshot_cache=SnapshotCacheSetting(enabled=True, max_staleness_secs=30),
                    _transport=core.transport())
    try:
        with pytest.raises(VeloxError) as exc:
            c.list_instances_cached("svc", True)
        assert exc.value.kind is ErrorKind.NO_SNAPSHOT
    finally:
        c.close()

    c2 = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                     _transport=core.transport())
    try:
        with pytest.raises(VeloxError) as exc2:
            c2.list_instances_cached("svc", True)
        assert exc2.value.kind is ErrorKind.INVALID_PARAMETER
    finally:
        c2.close()


def test_healthy_filter_query():
    core = type(__import__("conftest").MockCore())()
    queries = []

    def handler(m, b, h):
        queries.append(h.get("x-mock-query") or "")
        return httpx.Response(200, content="[]")

    core.route(INSTANCE, handler)
    c = make_client(core)
    try:
        c.list_instances("svc", True)
        c.list_instances("svc", False)
        assert queries[0] == "healthy=true"
        assert queries[1] == ""
    finally:
        c.close()


def test_pure_functions_sanity():
    assert clamp_watch_timeout(301) == 300
    assert should_notify(False, 0, 7) is True
    assert mesh_url("http://m/", "svc", "p") == "http://m/proxy/svc/p"
    assert deep_equal({"a": 1}, {"a": 1}) is True
