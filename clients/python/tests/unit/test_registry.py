"""注册生命周期（S1/S11/AC-2/AC-15 口径；httpx.MockTransport）。"""
import time

import httpx
import pytest

from velox_client import (
    ClientEvent,
    DeregisterOutcome,
    ErrorKind,
    VeloxClient,
    VeloxError,
    register_request,
)
from conftest import RecordingLogger, fast_read

ID1 = "/api/v1/registry/services/demo/instances/id-1"
HB = "/api/v1/registry/services/demo/instances/id-1/heartbeat"
REG = "/api/v1/registry/services/demo/instances"


def make_mock(fail_beats: int = 0, fail_del: bool = False):
    state = {"beats": 0, "deletes": 0}
    core = type(__import__("conftest").MockCore())()

    def reg(m, b, h):
        return httpx.Response(200, content='{"id":"id-1"}')

    def dele(m, b, h):
        if fail_del:
            return httpx.Response(500, content='{"code":"persist_failed","message":"down"}')
        state["deletes"] += 1
        return httpx.Response(200, content='{"ok":true}')

    def beat(m, b, h):
        state["beats"] += 1
        if state["beats"] <= fail_beats:
            return httpx.Response(404, content='{"code":"instance_not_found","message":"expired"}')
        return httpx.Response(200, content='{"ok":true}')

    core.route(REG, reg)
    core.route(ID1, dele)
    core.route(HB, beat)
    return core, state


def wait_for(cond, within_ms):
    import time as _t

    deadline = _t.monotonic() + within_ms / 1000
    while _t.monotonic() < deadline:
        if cond():
            return
        time.sleep(0.02)
    pytest.fail(f"condition not met within {within_ms}ms")


def test_register_deregister_lifecycle():
    core, state = make_mock()
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    _transport=core.transport())
    try:
        h = c.register(register_request("demo", "127.0.0.1", 9100))
        assert h.id == "id-1"
        assert h.service == "demo"
        assert c.deregister(h) is DeregisterOutcome.DEREGISTERED
        assert h.is_deregistered() is True
        assert c.deregister(h) is DeregisterOutcome.ALREADY_DEREGISTERED
        assert state["deletes"] == 1, "本地已注销直接返回，不发请求"
    finally:
        c.close()


def test_deregister_404_idempotent():
    core, _state = make_mock()
    core.routes[ID1] = lambda m, b, h: httpx.Response(
        404, content='{"code":"instance_not_found","message":"expired"}')
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    _transport=core.transport())
    try:
        h = c.register(register_request("demo", "127.0.0.1", 9100))
        assert c.deregister(h) is DeregisterOutcome.ALREADY_DEREGISTERED
    finally:
        c.close()


def test_deregister_failure_resets_flag():
    core, _state = make_mock(fail_del=True)
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    _transport=core.transport())
    try:
        h = c.register(register_request("demo", "127.0.0.1", 9100))
        with pytest.raises(VeloxError):
            c.deregister(h)
        assert h.is_deregistered() is False, "失败后复位标记允许显式重试"
    finally:
        c.close()


def test_heartbeat_ticks_and_stop():
    core, state = make_mock()
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    _transport=core.transport())
    try:
        h = c.register(register_request("demo", "127.0.0.1", 9100))
        ctl = h.heartbeat_control()
        assert ctl.interval_secs() == 10, "默认 ttl/3"
        ctl.set_interval_secs(1)  # 立即生效于下一轮（Q5）
        assert ctl.interval_secs() == 1
        wait_for(lambda: state["beats"] >= 2, 3000)
        before = state["beats"]
        c.deregister(h)
        time.sleep(1.4)
        assert state["beats"] == before, "注销后心跳停止"
        assert state["deletes"] == 1
    finally:
        c.close()


def test_heartbeat_pause_resume():
    core, state = make_mock()
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    _transport=core.transport())
    try:
        h = c.register(register_request("demo", "127.0.0.1", 9100))
        ctl = h.heartbeat_control()
        ctl.set_interval_secs(1)
        wait_for(lambda: state["beats"] >= 1, 2500)
        ctl.pause()
        assert ctl.is_paused() is True
        time.sleep(1.5)
        paused_at = state["beats"]
        assert paused_at < 3, f"暂停应基本停跳（在途一次不受影响），got {paused_at}"
        ctl.resume()
        wait_for(lambda: state["beats"] >= paused_at + 1, 2500)
    finally:
        c.close()


def test_heartbeat_404_stops_task():
    core, state = make_mock(fail_beats=1)
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    _transport=core.transport())
    try:
        logger = RecordingLogger()
        c.set_logger(logger)
        h = c.register(register_request("demo", "127.0.0.1", 9100))
        h.heartbeat_control().set_interval_secs(1)
        wait_for(lambda: any(n == ClientEvent.HEARTBEAT_FAILED_BACKOFF.value and
                             "terminal" in d for n, d in logger.events), 3000)
        time.sleep(1.2)
        assert state["beats"] == 1, "404 终态后任务停止"
    finally:
        c.close()


def test_heartbeat_backoff_cap_and_recovery():
    beats = {"n": 0}
    core, _state = make_mock()
    core.routes[HB] = lambda m, b, h: (
        httpx.Response(500, content='{"code":"persist_failed","message":"down"}')
        if _bump(beats) <= 2 else httpx.Response(200, content='{"ok":true}'))
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    _transport=core.transport())
    try:
        logger = RecordingLogger()
        c.set_logger(logger)
        h = c.register(register_request("demo", "127.0.0.1", 9100))
        h.heartbeat_control().set_interval_secs(1)
        wait_for(lambda: logger.has(ClientEvent.RESUMED_RENEWAL.value), 5000)
        assert logger.has(ClientEvent.HEARTBEAT_FAILED_BACKOFF.value)
    finally:
        c.close()


def _bump(d):
    d["n"] += 1
    return d["n"]


def test_close_auto_deregister():
    core, state = make_mock()
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    _transport=core.transport())
    logger = RecordingLogger()
    c.set_logger(logger)
    c.register(register_request("demo", "127.0.0.1", 9100))
    c.close()
    assert state["deletes"] == 1, "close 兜底注销 1 次"
    assert logger.has(ClientEvent.AUTO_DEREGISTER_TRIGGERED.value)


def test_repeated_register_creates_new_instance():
    counter = {"n": 0}
    core, _state = make_mock()
    core.routes[REG] = lambda m, b, h: (
        httpx.Response(200, content=f'{{"id":"id-{_bump(counter)}"}}'))
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    _transport=core.transport())
    try:
        h1 = c.register(register_request("demo", "127.0.0.1", 9100))
        h2 = c.register(register_request("demo", "127.0.0.1", 9100))
        assert h1.id != h2.id, "重复 register 必须创建新实例"
    finally:
        c.close()


def test_register_param_validation():
    core, _state = make_mock()
    c = VeloxClient(registry_endpoint="http://mock", retry_read=fast_read(),
                    _transport=core.transport())
    try:
        with pytest.raises(VeloxError) as exc:
            c.register(register_request(" ", "127.0.0.1", 9100))
        assert exc.value.kind is ErrorKind.INVALID_PARAMETER
    finally:
        c.close()
