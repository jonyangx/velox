# python examples/basic.py
# 最小可运行示例（FR-12）：注册 → 观察 ≥1 心跳 → 经 mesh 调用 → graceful 注销。
import time

from velox_client import MeshRequest, create_client, register_request


def main() -> None:
    client = create_client(
        registry_endpoint="http://127.0.0.1:8300",  # 或环境变量 VELOX_CLIENT__REGISTRY_ENDPOINT
        mesh_endpoint="http://127.0.0.1:8100",
    )

    # 注册（SDK 内置心跳任务，间隔默认 ttl/3 = 10s）
    handle = client.register(register_request("demo-consumer-py", "127.0.0.1", 9260))
    print(f"registered: id={handle.id}（心跳 ttl/3 默认 10s）")
    time.sleep(11)  # 观察 ≥1 心跳周期

    # 经 mesh 服务名调用（非 2xx 归结构化错误）
    try:
        resp = client.invoke(MeshRequest(service="demo-provider", path="greeting"))
        print(f"mesh invoke: status={resp.status} body={resp.text}")
    except Exception as err:  # noqa: BLE001
        print(f"mesh invoke failed: {err}")

    # graceful 注销 + 关停后台任务
    client.deregister(handle)
    client.close()
    print("done")


if __name__ == "__main__":
    main()
