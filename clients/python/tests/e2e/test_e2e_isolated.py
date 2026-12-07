"""velox-client（Python SDK）子系统级隔离 E2E 测试套件（BRD-006：K1–K6）。

隔离边界：SDK 全部出站请求经真实回环 HTTP（``127.0.0.1:0``）指向本地
``MockRegistry`` / ``MockConfig`` / ``MockMesh``；可观测性经内存 ``StubLogger`` 断言，
无磁盘副作用；不启动任何真实 velox 子系统。
"""
from __future__ import annotations

import threading
import time
from typing import Any, Callable

import pytest

from velox_client import (
    ChangeEvent,
    ClientEvent,
    ClientSettings,
    DeregisterOutcome,
    ErrorKind,
    InjectContext,
    MeshRequest,
    RegisterRequest,
    RetryPolicy,
    SnapshotCacheSetting,
    TransportKind,
    VeloxClient,
    VeloxError,
)

from .mocks import (
    MockConfig,
    MockInstance,
    MockMesh,
    MockRegistry,
    MockResponseSpec,
)

pytestmark = pytest.mark.e2e


class StubLogger:
    """内存 Stub Logger：线程安全地记录 SDK 事件（E1–E8）供断言。"""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._events: list[tuple[ClientEvent, str]] = []

    def event(self, event: ClientEvent, detail: str) -> None:
        with self._lock:
            self._events.append((event, detail))

    def has(self, event: ClientEvent) -> bool:
        with self._lock:
            return any(ev is event for ev, _ in self._events)

    def details(self) -> list[str]:
        with self._lock:
            return [f"{ev.value} {detail}" for ev, detail in self._events]


def _fast(max_attempts: int) -> RetryPolicy:
    return RetryPolicy(
        max_attempts=max_attempts,
        base_delay_ms=10,
        max_delay_ms=40,
        jitter=False,
    )


def _base_options(reg: str, cfg: str, mesh: str, **overrides: Any) -> dict[str, Any]:
    opts: dict[str, Any] = {
        "registry_endpoint": reg,
        "config_endpoint": cfg,
        "mesh_endpoint": mesh,
        "request_timeout_ms": 2000,
        "retry_read": _fast(5),
    }
    opts.update(overrides)
    return opts


def _wait_until(deadline_s: float, predicate: Callable[[], bool]) -> bool:
    end = time.monotonic() + deadline_s
    while time.monotonic() < end:
        if predicate():
            return True
        time.sleep(0.02)
    return predicate()


# ============================================================================
# K1：配置与地址解析（构造参数 > 环境变量 > 默认值；非法参数构造期拒绝）
# ============================================================================


def test_k1_settings_resolution_priority_and_invalid_parameter(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("VELOX_CLIENT__REGISTRY_ENDPOINT", "http://10.9.9.9:18300")
    monkeypatch.delenv("VELOX_CLIENT__CONFIG_ENDPOINT", raising=False)
    monkeypatch.delenv("VELOX_CLIENT__MESH_ENDPOINT", raising=False)

    settings_env = ClientSettings.builder().build()
    assert settings_env.registry_endpoint == "http://10.9.9.9:18300", "环境变量应覆盖默认值"
    assert settings_env.config_endpoint == "http://127.0.0.1:8200", "缺省应回落默认值"
    assert settings_env.mesh_endpoint == "http://127.0.0.1:8100"
    assert settings_env.heartbeat_interval_secs == 10, "默认心跳间隔应为 ttl/3 = 10"

    settings_explicit = (
        ClientSettings.builder()
        .registry_endpoint("http://127.0.0.1:1")
        .build()
    )
    assert settings_explicit.registry_endpoint == "http://127.0.0.1:1", "构造参数应优先于环境变量"

    invalid_builders = [
        lambda: ClientSettings.builder().registry_endpoint("not a url").build(),
        lambda: (
            ClientSettings.builder()
            .heartbeat_ttl_secs(3)
            .heartbeat_interval_secs(3)
            .build()
        ),
        lambda: ClientSettings.builder().watch_timeout_secs(301).build(),
        lambda: ClientSettings.builder().config_poll_interval_ms(0).build(),
        lambda: ClientSettings.builder().retry_read(_fast(0)).build(),
    ]
    for build_fn in invalid_builders:
        with pytest.raises(VeloxError) as exc_info:
            build_fn()
        assert exc_info.value.kind is ErrorKind.INVALID_PARAMETER


# ============================================================================
# K2：注册生命周期（register → 自动心跳 → 幂等 deregister → 404 终态 → 写快失败 → close）
# ============================================================================


def test_k2_lifecycle_against_mock_registry() -> None:
    with MockRegistry() as reg:
        logger = StubLogger()
        client = VeloxClient(
            **_base_options(reg.base_url, reg.base_url, reg.base_url),
            heartbeat_ttl_secs=3,
            heartbeat_interval_secs=1,
            retry_write=_fast(1),
        )
        client.set_logger(logger)
        try:
            # register：Mock Registry 收到 POST，实例立即可查询
            handle = client.register(
                RegisterRequest("k2-svc", "127.0.0.1", 9100).with_metadata("zone", "az1")
            )
            assert logger.has(ClientEvent.REGISTER_OK)
            listed = client.list_instances("k2-svc", True)
            assert len(listed) == 1
            assert listed[0].id == handle.id
            assert listed[0].metadata.get("zone") == "az1"
            assert listed[0].healthy is True

            # 自动心跳：至少 1 次 PUT .../heartbeat 到达 Mock Registry
            hb_seen = _wait_until(
                3.0,
                lambda: any(
                    r.method == "PUT" and r.path.endswith("/heartbeat")
                    for r in reg.recorded_requests()
                ),
            )
            assert hb_seen, "SDK 应按配置间隔自动发送心跳"

            # 显式 deregister 幂等：首次 DEREGISTERED，再次 ALREADY_DEREGISTERED 且 0 额外请求
            assert client.deregister(handle) is DeregisterOutcome.DEREGISTERED
            before = reg.request_count()
            assert client.deregister(handle) is DeregisterOutcome.ALREADY_DEREGISTERED
            assert reg.request_count() == before, "本地幂等注销不应发出额外 HTTP 请求"

            with pytest.raises(VeloxError) as exc_info:
                client.list_instances("k2-svc", True)
            assert exc_info.value.kind is ErrorKind.API
            assert exc_info.value.status == 404
            assert exc_info.value.code == "service_not_found"

            # 心跳 404 instance_not_found 终态：停止心跳任务并发 E3 terminal 事件
            h2 = client.register(RegisterRequest("k2-svc", "127.0.0.1", 9101))
            reg.set_heartbeat_404(True)
            terminal_seen = _wait_until(
                3.0,
                lambda: any(
                    "terminal: instance_not_found" in d for d in logger.details()
                ),
            )
            assert terminal_seen, f"心跳 404 应触发 E3 终态事件：{logger.details()}"
            assert _wait_until(1.0, lambda: not h2._thread.is_alive()), "心跳线程应在终态退出"
            reg.set_heartbeat_404(False)

            # 写操作快速失败：persist_failed → 仅 1 次请求即返 Api 500 + E5
            reg.set_persist_failed(True)
            before_fail = reg.request_count()
            with pytest.raises(VeloxError) as exc_info:
                client.register(RegisterRequest("k2-svc", "127.0.0.1", 9102))
            assert exc_info.value.kind is ErrorKind.API
            assert exc_info.value.status == 500
            assert exc_info.value.code == "persist_failed"
            assert reg.request_count() - before_fail == 1, "写操作默认 max_attempts=1 应快速失败"
            assert logger.has(ClientEvent.WRITE_FAIL_FAST)
            reg.set_persist_failed(False)

            client.deregister(h2)
        finally:
            client.close()

        # close 后继续调用应抛 ErrorKind.CLOSED
        with pytest.raises(VeloxError) as exc_info:
            client.list_services()
        assert exc_info.value.kind is ErrorKind.CLOSED


# ============================================================================
# K3：服务发现与降级（直连 / 快照缓存 / 控制面故障只读降级 / NoSnapshot / 恢复刷新）
# ============================================================================


def test_k3_discovery_cache_degrade_and_recovery() -> None:
    with MockRegistry() as reg:
        reg.set_services(
            {"k3-svc": [MockInstance.healthy_instance("k3-svc", "10.0.0.1", 9000)]}
        )
        logger = StubLogger()
        client = VeloxClient(
            **_base_options(
                reg.base_url,
                reg.base_url,
                reg.base_url,
                retry_read=_fast(1),
                snapshot_cache=SnapshotCacheSetting(
                    enabled=True,
                    refresh_interval_secs=0,
                    max_staleness_secs=0,
                ),
            ),
        )
        client.set_logger(logger)
        try:
            assert client.list_services() == ["k3-svc"]
            live = client.list_instances_cached("k3-svc", True)
            assert live.degraded is False
            assert len(live.data) == 1
            assert live.data[0].address == "10.0.0.1"

            # 控制面故障：等待 5ms 使 max_staleness_secs=0 快照超龄，走 live 失败 → 只读降级 + E4
            reg.set_unavailable(True)
            time.sleep(0.005)
            degraded = client.list_instances_cached("k3-svc", True)
            assert degraded.degraded is True
            assert degraded.data[0].address == "10.0.0.1"
            assert logger.has(ClientEvent.DEGRADED_READ)

            # 从未缓存的服务应返回 NoSnapshot
            with pytest.raises(VeloxError) as exc_info:
                client.list_instances_cached("never-cached", True)
            assert exc_info.value.kind is ErrorKind.NO_SNAPSHOT

            # 控制面恢复后显式刷新，快照追平新实例且不再降级
            reg.set_unavailable(False)
            reg.set_service_instances(
                "k3-svc",
                [MockInstance.healthy_instance("k3-svc", "10.0.0.2", 9001)],
            )
            refreshed = client.refresh_instances("k3-svc", True)
            assert len(refreshed) == 1
            assert refreshed[0].address == "10.0.0.2"

            after = client.list_instances_cached("k3-svc", True)
            assert after.degraded is False
            assert after.data[0].address == "10.0.0.2"
        finally:
            client.close()


# ============================================================================
# K4：Watch 订阅（首轮快照 / 空转不回调 / 挂起变更回调 / 503 重连 E8 / 恢复补齐）
# ============================================================================


def test_k4_watch_session_against_mock_registry() -> None:
    with MockRegistry() as reg:
        reg.set_service_instances(
            "k4-svc",
            [MockInstance.healthy_instance("k4-svc", "10.0.0.1", 9000)],
        )  # index = 1
        logger = StubLogger()
        client = VeloxClient(
            **_base_options(reg.base_url, reg.base_url, reg.base_url),
            watch_timeout_secs=1,
            watch_request_margin_ms=1000,
        )
        client.set_logger(logger)

        ev_lock = threading.Lock()
        indices: list[int] = []

        def on_change(event: ChangeEvent) -> None:
            with ev_lock:
                indices.append(event.index)

        def snapshot_indices() -> list[int]:
            with ev_lock:
                return list(indices)

        session = client.watch(on_change)
        try:
            # 首轮应立即回调快照 index=1
            assert _wait_until(3.0, lambda: 1 in snapshot_indices()), "首轮应立即回调 index=1"

            # 空转超时（200 同 index）不应触发额外回调
            time.sleep(1.3)
            assert len(snapshot_indices()) == 1, f"空转不应触发额外回调：{snapshot_indices()}"

            # 挂起期间发生变更 → 即时唤醒回调 index=2
            reg.set_service_instances(
                "k4-svc",
                [
                    MockInstance.healthy_instance("k4-svc", "10.0.0.1", 9000),
                    MockInstance.healthy_instance("k4-svc", "10.0.0.2", 9001),
                ],
            )  # index = 2
            assert _wait_until(2.0, lambda: 2 in snapshot_indices()), "变更应即时唤醒并回调 index=2"

            # 503 触发 E8 WATCH_RECONNECT；故障期间变更在恢复后无缝补齐
            reg.set_unavailable(True)
            assert _wait_until(
                3.0, lambda: logger.has(ClientEvent.WATCH_RECONNECT)
            ), f"控制面 503 应触发 E8 WATCH_RECONNECT：{logger.details()}"

            reg.set_service_instances("k4-svc", [])  # index = 3（故障期间变更）
            reg.set_unavailable(False)
            assert _wait_until(
                3.0, lambda: 3 in snapshot_indices()
            ), f"恢复后应补齐故障期间变更 index=3：{snapshot_indices()}"

            # 校验所有 watch 请求携带合法 timeout_secs=1
            watch_reqs = [
                r for r in reg.recorded_requests() if r.path == "/api/v1/registry/watch"
            ]
            assert len(watch_reqs) >= 2
            for req in watch_reqs:
                assert "timeout_secs=1" in req.query
        finally:
            session.stop()
            client.close()


# ============================================================================
# K5：配置读取与轮询（整读 / 单键 / 404 / 429 退避消化与超限 / poll 首回调+去重+变更+停机）
# ============================================================================


def test_k5_config_read_rate_limit_and_poll_against_mock_config() -> None:
    with MockConfig() as cfg:
        cfg.set_value("app", "timeout", {"ms": 500})
        cfg.set_value("app", "flag", True)
        client = VeloxClient(
            **_base_options(cfg.base_url, cfg.base_url, cfg.base_url),
        )
        try:
            # 整读与单键读取
            all_cfg = client.get_config("app")
            assert all_cfg["timeout"] == {"ms": 500}
            assert client.get_config_key("app", "flag") is True

            # 缺失键透传 404 config_not_found
            with pytest.raises(VeloxError) as exc_info:
                client.get_config_key("app", "missing")
            assert exc_info.value.kind is ErrorKind.API
            assert exc_info.value.status == 404
            assert exc_info.value.code == "config_not_found"

            # 429 ×2 → 退避重试消化，共 3 次请求后成功
            before = cfg.request_count()
            cfg.fail_next_429(2)
            assert client.get_config_key("app", "flag") is True
            assert cfg.request_count() - before == 3

            # 429 ×10 → 达 max_attempts=5 上限后返回末次 429 错误
            before = cfg.request_count()
            cfg.fail_next_429(10)
            with pytest.raises(VeloxError) as exc_info:
                client.get_config("app")
            assert exc_info.value.kind is ErrorKind.API
            assert exc_info.value.status == 429
            assert exc_info.value.code == "too_many_requests"
            assert cfg.request_count() - before == 5
            cfg.fail_next_429(0)

            # config_poll：首次立即回调 → 相同值去重 → 变更再回调 → stop 停轮询
            poll_lock = threading.Lock()
            received: list[dict[str, Any]] = []

            def on_poll(_ns: str, values: dict[str, Any]) -> None:
                with poll_lock:
                    received.append(dict(values))

            def poll_count() -> int:
                with poll_lock:
                    return len(received)

            poll_handle = client.config_poll("app", 100, on_poll)
            try:
                assert _wait_until(2.0, lambda: poll_count() >= 1), "poll 应立即触发首次回调"
                time.sleep(0.35)
                assert poll_count() == 1, "配置未变化时不应重复回调"

                cfg.set_value("app", "flag", False)
                assert _wait_until(2.0, lambda: poll_count() == 2), "配置变更后应再次回调"
                with poll_lock:
                    assert received[-1]["flag"] is False
            finally:
                poll_handle.stop()

            time.sleep(0.15)
            stopped_at = cfg.request_count()
            time.sleep(0.35)
            assert cfg.request_count() == stopped_at, "stop 后不应再继续发请求"

            # 非法轮询间隔（<=0）构造期拒绝
            for bad_interval in (0, -50):
                with pytest.raises(VeloxError) as exc_info:
                    client.config_poll("app", bad_interval, on_poll)
                assert exc_info.value.kind is ErrorKind.INVALID_PARAMETER
        finally:
            client.close()


# ============================================================================
# K6：Mesh 代理、错误模型与扩展点（路径拼接 / 头注入 / 不重试 / 502 未知体 / 超时）
# ============================================================================


def test_k6_mesh_invoke_error_model_and_header_injection() -> None:
    with MockMesh() as mesh:
        mesh.set_default_response(MockResponseSpec(body='{"hello":"world"}'))
        mesh.set_service_response(
            "bad",
            MockResponseSpec(
                status=404,
                body='{"code":"no_healthy_instance","message":"no healthy instance"}',
            ),
        )
        mesh.set_service_response(
            "raw",
            MockResponseSpec(
                status=502,
                content_type="text/html",
                body="<html>bad gateway</html>",
            ),
        )
        mesh.set_service_response("slow", MockResponseSpec(delay_s=0.8))

        client = VeloxClient(
            **_base_options(mesh.base_url, mesh.base_url, mesh.base_url),
            default_headers=[("x-tenant", "t1")],
        )

        def trace_injector(ctx: InjectContext, headers: dict[str, str]) -> None:
            headers["traceparent"] = (
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"
            )
            headers["x-inject-target"] = ctx.target.value

        client.set_header_injector(trace_injector)
        slow_client = VeloxClient(
            **_base_options(
                mesh.base_url,
                mesh.base_url,
                mesh.base_url,
                request_timeout_ms=200,
            ),
        )
        try:
            # 路径拼接 + 2xx JSON 透传 + default_headers + header_injector(target=mesh)
            resp = client.invoke(MeshRequest.get("greeter", "api/v1/hello"))
            assert resp.status == 200
            assert resp.json()["hello"] == "world"

            rec = mesh.recorded_requests()
            first = rec[0]
            assert first.method == "GET"
            assert first.path == "/proxy/greeter/api/v1/hello"
            assert first.headers.get("x-tenant") == "t1"
            assert "traceparent" in first.headers
            assert first.headers.get("x-inject-target") == "mesh"

            # velox JSON 404 → Api 稳定 code，且 mesh 默认 max_attempts=1 不重试
            before = mesh.request_count()
            with pytest.raises(VeloxError) as exc_info:
                client.invoke(MeshRequest.get("bad", ""))
            assert exc_info.value.kind is ErrorKind.API
            assert exc_info.value.status == 404
            assert exc_info.value.code == "no_healthy_instance"
            assert mesh.request_count() - before == 1, "mesh 调用默认不应重试"

            # 非 JSON 502 → UNKNOWN_RESPONSE 并保留状态码
            with pytest.raises(VeloxError) as exc_info:
                client.invoke(MeshRequest.get("raw", "x"))
            assert exc_info.value.kind is ErrorKind.UNKNOWN_RESPONSE
            assert exc_info.value.status == 502

            # 慢响应 + 短超时 → TRANSPORT (TIMEOUT)
            with pytest.raises(VeloxError) as exc_info:
                slow_client.invoke(MeshRequest.get("slow", ""))
            assert exc_info.value.kind is ErrorKind.TRANSPORT
            assert exc_info.value.transport is TransportKind.TIMEOUT
        finally:
            client.close()
            slow_client.close()
