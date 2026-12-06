"""跨语言一致断言场景（S1–S11 可执行子集；@pytest.mark.cons 门控，gate 以 -m "not cons" 排除）。

运行方式：bash clients/python/scripts/e2e.sh（三步编排）。
需要停核心/kill 实例的场景（S2 心跳容错、S10 控制面故障）由 TA 的 e2e 编排驱动。
"""
import time

import httpx
import pytest

from velox_client import (
    DeregisterOutcome,
    ErrorKind,
    MeshRequest,
    VeloxClient,
    VeloxError,
    register_request,
)

REG = "http://127.0.0.1:8300"


def core_healthy(endpoint: str) -> bool:
    try:
        resp = httpx.get(f"{endpoint}/healthz", timeout=1)
        return resp.status_code == 200
    except httpx.HTTPError:
        return False


def with_core(fn):
    if not core_healthy(REG):
        pytest.skip(f"core registry not healthy at {REG}")
    c = VeloxClient(registry_endpoint=REG)
    try:
        fn(c)
    finally:
        c.close()


def test_s1_lifecycle():
    def scenario(c: VeloxClient):
        h = c.register(register_request("cons-py-svc", "127.0.0.1", 9250))
        assert len(c.list_instances("cons-py-svc", True)) == 1
        time.sleep(4.5)  # ≥2 心跳周期（间隔 2s）
        instances = c.list_instances("cons-py-svc", True)
        assert len(instances) == 1
        assert instances[0].healthy is True
        assert c.deregister(h) is DeregisterOutcome.DEREGISTERED
        time.sleep(0.2)
        assert len(c.list_instances("cons-py-svc", True)) == 0, "注销后无残留"

    with_core(scenario)


def test_s3_discovery_filter():
    def scenario(c: VeloxClient):
        all_instances = c.list_instances("cons-py-svc", False)
        healthy = c.list_instances("cons-py-svc", True)
        assert len(healthy) <= len(all_instances)
        assert "cons-py-svc" in c.list_services()

    with_core(scenario)


def test_s5_watch_four_branches():
    def scenario(c: VeloxClient):
        got = []
        handle = c.watch(lambda e: got.append(e.index))
        deadline = time.monotonic() + 11
        while len(got) < 2 and time.monotonic() < deadline:
            time.sleep(0.05)
        handle.stop()
        assert len(got) >= 2, f"watch 回调不足：{got}"
        assert got[0] > 0

    with_core(scenario)


def test_s6_config_read():
    def scenario(c: VeloxClient):
        vals = c.get_config("cons-fixture")
        key = c.get_config_key("cons-fixture", "greeting")
        assert vals["greeting"] == key, "整读与单键一致"

    with_core(scenario)


def test_s7_mesh_invoke():
    def scenario(c: VeloxClient):
        resp = c.invoke(MeshRequest(service="demo-provider", path="greeting"))
        assert resp.status == 200

    with_core(scenario)


def test_s8_error_normalization():
    def scenario(c: VeloxClient):
        with pytest.raises(VeloxError) as e1:
            c.list_instances("no-such-service-cons", True)
        assert e1.value.kind is ErrorKind.API
        assert e1.value.code == "service_not_found"
        with pytest.raises(VeloxError) as e2:
            c.get_config("no-such-ns-cons")
        assert e2.value.code == "config_not_found"

    with_core(scenario)


def test_s11_idempotency_and_boundaries():
    def scenario(c: VeloxClient):
        h = c.register(register_request("cons-py-svc2", "127.0.0.1", 9251))
        assert c.deregister(h) is DeregisterOutcome.DEREGISTERED
        assert c.deregister(h) is DeregisterOutcome.ALREADY_DEREGISTERED
        h2 = c.register(register_request("cons-py-svc2", "127.0.0.1", 9251))
        assert h.id != h2.id, "重复 register 必须创建新实例"
        c.deregister(h2)

    with_core(scenario)
