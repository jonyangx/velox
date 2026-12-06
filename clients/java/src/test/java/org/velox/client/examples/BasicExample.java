package org.velox.client.examples;

import org.velox.client.VeloxClient;
import org.velox.client.registry.Lifecycle.InstanceHandle;
import org.velox.client.registry.RegistryTypes.RegisterRequest;

/**
 * 最小可运行示例（FR-12；main 方法形式）：注册 → 观察 ≥1 心跳 → 经 mesh 调用 → graceful 注销。
 * 运行：核心三件套起停后，`mvn -q test-compile exec:java -Dexec.mainClass=...`（或 IDE 直接运行）。
 */
public final class BasicExample {

  public static void main(String[] args) throws Exception {
    VeloxClient client =
        VeloxClient.builder()
            .registryEndpoint("http://127.0.0.1:8300") // 或环境变量 VELOX_CLIENT__REGISTRY_ENDPOINT
            .meshEndpoint("http://127.0.0.1:8100")
            .build(); // VeloxClientBuilder.build() 直接产出客户端（API 形态映射冻结口径）
    // 注册（SDK 内置心跳任务，间隔默认 ttl/3 = 10s）
    InstanceHandle handle =
        client.register(
            RegisterRequest.of("demo-consumer-java", "127.0.0.1", 9220)
                .withMetadata("lang", "java")
                .withMetadata("role", "example"));
    System.out.println("registered: id=" + handle.id() + "（心跳 ttl/3 默认 10s）");
    Thread.sleep(11_000); // 观察 ≥1 心跳周期

    // 经 mesh 服务名调用（非 2xx 归结构化错误）
    try {
      var resp = client.invoke(org.velox.client.mesh.MeshApi.MeshRequest.get("demo-provider", "greeting"));
      System.out.println("mesh invoke: status=" + resp.status + " body=" + resp.text());
    } catch (org.velox.client.VeloxError e) {
      System.out.println("mesh invoke failed: " + e.describe());
    }

    // graceful 注销 + 关停后台任务
    client.deregister(handle);
    client.close();
    System.out.println("done");
  }
}
