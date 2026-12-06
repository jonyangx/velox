package org.velox.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assumptions.assumeTrue;

import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import org.junit.jupiter.api.Tag;
import org.junit.jupiter.api.Test;
import org.velox.client.registry.Lifecycle;
import org.velox.client.registry.Lifecycle.InstanceHandle;
import org.velox.client.registry.RegistryTypes;
import org.velox.client.registry.RegistryTypes.RegisterRequest;
import org.velox.client.watch.WatchSession.ChangeEvent;

/**
 * 跨语言一致断言场景（S1–S11 中无需控制核心生命周期的直接子集；@Tag("cons") 门控，
 * surefire 默认排除，-Pe2e 启用）。
 * 运行方式：bash clients/java/scripts/e2e.sh（三步编排）。
 * 需要停核心/kill 实例的场景（S2 心跳容错、S10 控制面故障）由 TA 的 e2e 编排驱动。
 */
@Tag("cons")
class ConsScenariosTest {

  private static String envOr(String key, String def) {
    String v = System.getenv(key);
    return v == null || v.isEmpty() ? def : v;
  }

  private static boolean coreHealthy(String endpoint) {
    try {
      var resp =
          java.net.http.HttpClient.newHttpClient()
              .send(
                  java.net.http.HttpRequest.newBuilder(java.net.URI.create(endpoint + "/healthz"))
                      .GET()
                      .build(),
                  java.net.http.HttpResponse.BodyHandlers.ofString());
      return resp.statusCode() == 200;
    } catch (Exception e) {
      return false;
    }
  }

  private static void assumeCore(String endpoint) {
    assumeTrue(coreHealthy(endpoint), "core registry not healthy at " + endpoint);
  }

  private static VeloxClient client(String endpoint) {
    return VeloxClient.ofSettings(VeloxSettings.builder().registryEndpoint(endpoint).build());
  }

  /** S1 生命周期：register 可见 → ≥2 心跳周期（间隔≈ttl/3）→ graceful deregister 无残留。 */
  @Test
  void s1Lifecycle() throws Exception {
    String reg = envOr("VELOX_CONS_REGISTRY", "http://127.0.0.1:8300");
    assumeCore(reg);
    VeloxClient client =
        VeloxClient.ofSettings(
            VeloxSettings.builder()
                .registryEndpoint(reg)
                .heartbeatTtlSecs(6)
                .heartbeatIntervalSecs(2)
                .build());
    try {
      InstanceHandle h =
          client.register(
              RegisterRequest.of("cons-java-svc", "127.0.0.1", 9211)
                  .withMetadata("lang", "java"));
      assertEquals(1, client.listInstances("cons-java-svc", true).size());
      Thread.sleep(4500); // ≥2 心跳周期
      List<RegistryTypes.InstanceView> instances = client.listInstances("cons-java-svc", true);
      assertEquals(1, instances.size());
      assertTrue(instances.get(0).healthy);
      assertEquals(RegistryTypes.DeregisterOutcome.DEREGISTERED, client.deregister(h));
      Thread.sleep(200);
      // BUG-3：registry 在服务最后一个实例注销后删除服务条目（既有语义），
      // 404 service_not_found 与空列表均判通过。
      try {
        assertEquals(0, client.listInstances("cons-java-svc", true).size(), "注销后无残留");
      } catch (VeloxError err) {
        assertTrue(
            err.kind() == VeloxError.Kind.API && "service_not_found".equals(err.code()),
            "注销后复查出现非预期错误: " + err.describe());
      }
    } finally {
      client.close();
    }
  }

  /** BUG-4：S3 收尾清理（服务条目清理 404 容忍，语义同 S1③）。 */
  private void cleanupHandle(VeloxClient client, Lifecycle.InstanceHandle h) {
    try {
      client.deregister(h);
    } catch (VeloxError err) {
      assertTrue(
          err.kind() == VeloxError.Kind.API && "service_not_found".equals(err.code()),
          "清理注销出现非预期错误: " + err.describe());
    }
  }

  /** S3 发现过滤：自带夹具（2 服务 3 实例；BUG-4 修复：不依赖 S1 注册残留）→
   * 服务列表 / 全量列表 / healthy 过滤正确。静态实例的「不健康」收敛由 registry TTL 决定，
   * 测试窗口内只断言确定性关系（healthy ⊆ 全量、维持心跳实例必在 healthy 列表）。 */
  @Test
  void s3DiscoveryFilter() throws Exception {
    String reg = envOr("VELOX_CONS_REGISTRY", "http://127.0.0.1:8300");
    assumeCore(reg);
    VeloxClient client =
        VeloxClient.ofSettings(
            VeloxSettings.builder()
                .registryEndpoint(reg)
                .heartbeatTtlSecs(6)
                .heartbeatIntervalSecs(2)
                .build());
    try {
      Lifecycle.InstanceHandle kept =
          client.register(
              RegisterRequest.of("cons-java-svc-a", "127.0.0.1", 9341)
                  .withMetadata("fixture", "kept"));
      Lifecycle.InstanceHandle stale =
          client.register(
              RegisterRequest.of("cons-java-svc-a", "127.0.0.1", 9342)
                  .withMetadata("fixture", "stale"));
      Lifecycle.InstanceHandle svcB =
          client.register(RegisterRequest.of("cons-java-svc-b", "127.0.0.1", 9343));
      try {
        List<String> services = client.listServices();
        assertTrue(services.contains("cons-java-svc-a"), "service list missing svc-a: " + services);
        assertTrue(services.contains("cons-java-svc-b"), "service list missing svc-b: " + services);
        List<RegistryTypes.InstanceView> all = client.listInstances("cons-java-svc-a", false);
        boolean seenKept = false;
        boolean seenStale = false;
        for (RegistryTypes.InstanceView i : all) {
          if (i.id.equals(kept.id())) {
            seenKept = true;
          }
          if (i.id.equals(stale.id())) {
            seenStale = true;
          }
        }
        assertTrue(seenKept, "all list missing kept: " + all);
        assertTrue(seenStale, "all list missing stale: " + all);
        List<RegistryTypes.InstanceView> healthy = client.listInstances("cons-java-svc-a", true);
        assertTrue(healthy.size() <= all.size(), "healthy ⊆ 全量");
        boolean keptHealthy = false;
        for (RegistryTypes.InstanceView i : healthy) {
          assertTrue(i.healthy, "healthy 过滤只返回健康实例");
          if (i.id.equals(kept.id())) {
            keptHealthy = true;
          }
        }
        assertTrue(keptHealthy, "维持心跳实例必在 healthy 列表: " + healthy);
      } finally {
        cleanupHandle(client, kept);
        cleanupHandle(client, stale);
        cleanupHandle(client, svcB);
      }
    } finally {
      client.close();
    }
  }

  /** S5 watch 四分支：首轮快照回调 + 变更回调。 */
  @Test
  void s5WatchFourBranches() throws Exception {
    String reg = envOr("VELOX_CONS_REGISTRY", "http://127.0.0.1:8300");
    assumeCore(reg);
    VeloxClient client =
        VeloxClient.ofSettings(
            VeloxSettings.builder().registryEndpoint(reg).watchTimeoutSecs(2).build());
    try {
      List<Long> got = new CopyOnWriteArrayList<>();
      client.watch((ChangeEvent e) -> got.add(e.index));
      long deadline = System.currentTimeMillis() + 5000;
      while (got.isEmpty() && System.currentTimeMillis() < deadline) {
        Thread.sleep(50);
      }
      assertFalse(got.isEmpty(), "首轮快照回调缺失");
      assertTrue(got.get(0) > 0);
      deadline = System.currentTimeMillis() + 6000;
      while (got.size() < 2 && System.currentTimeMillis() < deadline) {
        Thread.sleep(50);
      }
      assertTrue(got.size() >= 2, "变更传播缺失");
    } finally {
      client.close();
    }
  }

  /** S6 配置读取：ns 整读 + 单键一致（fixture 由 e2e 编排写入）。 */
  @Test
  void s6ConfigRead() {
    String cfg = envOr("VELOX_CONS_CONFIG", "http://127.0.0.1:8200");
    assumeCore(cfg);
    VeloxClient client =
        VeloxClient.ofSettings(VeloxSettings.builder().configEndpoint(cfg).build());
    try {
      var vals = client.getConfig("cons-fixture");
      var key = client.getConfigKey("cons-fixture", "greeting");
      assertEquals(key.asText(), vals.get("greeting").asText(), "整读与单键一致");
    } finally {
      client.close();
    }
  }

  /** S7 mesh 调用：服务名调用 2xx（目标为 demo-provider，由 e2e 编排起）。 */
  @Test
  void s7MeshInvoke() {
    String mesh = envOr("VELOX_CONS_MESH", "http://127.0.0.1:8100");
    assumeCore(mesh);
    VeloxClient client =
        VeloxClient.ofSettings(VeloxSettings.builder().meshEndpoint(mesh).build());
    try {
      var resp =
          client.invoke(
              org.velox.client.mesh.MeshApi.MeshRequest.get("demo-provider", "api/v1/greeting/velox"));
      assertEquals(200, resp.status);
    } finally {
      client.close();
    }
  }

  /** S8 错误归一：稳定 code 透传可分支（对核心真实 404）。 */
  @Test
  void s8ErrorNormalization() {
    String reg = envOr("VELOX_CONS_REGISTRY", "http://127.0.0.1:8300");
    String cfg = envOr("VELOX_CONS_CONFIG", "http://127.0.0.1:8200");
    assumeCore(reg);
    VeloxClient client =
        VeloxClient.ofSettings(
            VeloxSettings.builder().registryEndpoint(reg).configEndpoint(cfg).build());
    try {
      VeloxError e1 =
          org.junit.jupiter.api.Assertions.assertThrows(
              VeloxError.class, () -> client.listInstances("no-such-service-cons", true));
      assertEquals(VeloxError.Kind.API, e1.kind());
      assertEquals("service_not_found", e1.code());
      VeloxError e2 =
          org.junit.jupiter.api.Assertions.assertThrows(
              VeloxError.class, () -> client.getConfig("no-such-ns-cons"));
      assertEquals("config_not_found", e2.code());
    } finally {
      client.close();
    }
  }

  /** S11 幂等与边界：重复 deregister 幂等；重复 register 新实例。 */
  @Test
  void s11IdempotencyAndBoundaries() {
    String reg = envOr("VELOX_CONS_REGISTRY", "http://127.0.0.1:8300");
    assumeCore(reg);
    VeloxClient client =
        VeloxClient.ofSettings(
            VeloxSettings.builder()
                .registryEndpoint(reg)
                .heartbeatTtlSecs(30)
                .heartbeatIntervalSecs(10)
                .build());
    try {
      InstanceHandle h =
          client.register(RegisterRequest.of("cons-java-svc2", "127.0.0.1", 9212));
      assertEquals(RegistryTypes.DeregisterOutcome.DEREGISTERED, client.deregister(h));
      assertEquals(
          RegistryTypes.DeregisterOutcome.ALREADY_DEREGISTERED, client.deregister(h));
      InstanceHandle h2 =
          client.register(RegisterRequest.of("cons-java-svc2", "127.0.0.1", 9212));
      assertNotEquals(h.id(), h2.id(), "重复 register 必须创建新实例");
      client.deregister(h2);
    } finally {
      client.close();
    }
  }
}
