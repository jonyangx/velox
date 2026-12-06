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


def assert_no_residual(c: VeloxClient, service: str) -> None:
    """BUG-3：S1③ 注销无残留——registry 在服务最后一个实例注销后删除服务条目（既有语义），
    404 service_not_found 与空列表均判通过。"""
    try:
        instances = c.list_instances(service, True)
        assert len(instances) == 0, f"注销后残留 {len(instances)} 个实例"
    except VeloxError as err:
        assert err.kind is ErrorKind.API and err.code == "service_not_found", \
            f"注销后复查出现非预期错误: {err.describe()}"


def cleanup_handle(c: VeloxClient, handle) -> None:
    """BUG-4：S3 收尾清理（服务条目清理 404 容忍，语义同 S1③）。"""
    try:
        c.deregister(handle)
    except VeloxError as err:
        assert err.kind is ErrorKind.API and err.code == "service_not_found", \
            f"清理注销出现非预期错误: {err.describe()}"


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
        assert_no_residual(c, "cons-py-svc")

    with_core(scenario)


def test_s3_discovery_filter():
    def scenario(c: VeloxClient):
        # BUG-4 修复：S3 自备夹具（2 服务 3 实例），不依赖 S1 注册残留。
        # 静态实例的「不健康」收敛由 registry TTL 决定，测试窗口内只断言确定性关系
        # （healthy ⊆ 全量、维持心跳实例必在 healthy 列表）。
        kept = c.register(register_request("cons-py-svc-a", "127.0.0.1", 9351))
        stale = c.register(register_request("cons-py-svc-a", "127.0.0.1", 9352))
        svc_b = c.register(register_request("cons-py-svc-b", "127.0.0.1", 9353))
        try:
            services = c.list_services()
            assert "cons-py-svc-a" in services, f"service list missing svc-a: {services}"
            assert "cons-py-svc-b" in services, f"service list missing svc-b: {services}"
            all_instances = c.list_instances("cons-py-svc-a", False)
            ids = {i.id for i in all_instances}
            assert kept.id in ids, f"all list missing kept: {all_instances}"
            assert stale.id in ids, f"all list missing stale: {all_instances}"
            healthy = c.list_instances("cons-py-svc-a", True)
            assert len(healthy) <= len(all_instances), "healthy ⊆ 全量"
            for i in healthy:
                assert i.healthy is True, "healthy 过滤只返回健康实例"
            assert kept.id in {i.id for i in healthy}, \
                f"维持心跳实例必在 healthy 列表: {healthy}"
        finally:
            cleanup_handle(c, kept)
            cleanup_handle(c, stale)
            cleanup_handle(c, svc_b)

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
        # BUG-5：完整相对路径（provider 路由 /api/v1/greeting/{name}，与 acceptance.sh 一致）。
        resp = c.invoke(MeshRequest(service="demo-provider", path="api/v1/greeting/velox"))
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
