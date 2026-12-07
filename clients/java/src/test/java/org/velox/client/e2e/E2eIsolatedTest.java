package org.velox.client.e2e;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.fasterxml.jackson.databind.JsonNode;
import java.io.IOException;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.function.BooleanSupplier;
import org.junit.jupiter.api.Test;
import org.velox.client.ClientLogger;
import org.velox.client.RetryPolicy;
import org.velox.client.Snapshot;
import org.velox.client.VeloxClient;
import org.velox.client.VeloxError;
import org.velox.client.VeloxSettings;
import org.velox.client.configcenter.ConfigApi;
import org.velox.client.mesh.MeshApi;
import org.velox.client.registry.Lifecycle;
import org.velox.client.registry.RegistryTypes;
import org.velox.client.watch.WatchSession;

/**
 * velox-client（Java SDK）子系统级隔离 E2E 测试套件（BRD-006：K1–K6）。
 *
 * <p>全部调用指向本地回环 {@link E2eMocks}（Mock Registry / Mock Config / Mock Mesh），
 * 日志依赖通过 {@link ClientLogger} 内存 stub 断言，零外部进程与网络依赖。
 */
class E2eIsolatedTest {

  private static final class StubLogger implements ClientLogger {
    record Entry(ClientEvent event, String detail) {}

    final List<Entry> entries = new CopyOnWriteArrayList<>();

    @Override
    public void event(ClientEvent event, String detail) {
      entries.add(new Entry(event, detail));
    }

    boolean has(ClientEvent event) {
      return entries.stream().anyMatch(e -> e.event == event);
    }

    boolean hasDetail(String substr) {
      return entries.stream().anyMatch(e -> e.detail != null && e.detail.contains(substr));
    }
  }

  private static RetryPolicy fastRetry(int maxAttempts) {
    return new RetryPolicy(maxAttempts, 10, 40, false);
  }

  private static boolean waitUntil(long timeoutMs, BooleanSupplier cond) throws InterruptedException {
    long deadline = System.currentTimeMillis() + timeoutMs;
    while (System.currentTimeMillis() < deadline) {
      if (cond.getAsBoolean()) {
        return true;
      }
      Thread.sleep(20);
    }
    return cond.getAsBoolean();
  }

  // ============================================================================
  // K1：配置与地址解析（构造参数 > 环境变量 > 默认值；非法参数构造期拒绝）
  // ============================================================================

  @Test
  void k1SettingsResolutionPriorityAndValidation() {
    Map<String, String> env = Map.of("VELOX_CLIENT__REGISTRY_ENDPOINT", "http://10.9.9.9:18300");
    VeloxSettings s = VeloxSettings.builderWithEnv(env::get).build();
    assertEquals("http://10.9.9.9:18300", s.registryEndpoint, "env 应覆盖默认");
    assertEquals("http://127.0.0.1:8200", s.configEndpoint);
    assertEquals("http://127.0.0.1:8100", s.meshEndpoint);
    assertEquals(10, s.heartbeatIntervalSecs, "默认 ttl/3 = 10");

    VeloxSettings s2 =
        VeloxSettings.builderWithEnv(env::get).registryEndpoint("http://127.0.0.1:1").build();
    assertEquals("http://127.0.0.1:1", s2.registryEndpoint, "构造参数优先于 env");

    assertEquals(
        VeloxError.Kind.INVALID_PARAMETER,
        assertThrows(VeloxError.class, () -> VeloxSettings.builder().registryEndpoint("not-a-url").build()).kind());
    assertEquals(
        VeloxError.Kind.INVALID_PARAMETER,
        assertThrows(
                VeloxError.class,
                () -> VeloxSettings.builder().heartbeatTtlSecs(3).heartbeatIntervalSecs(3).build())
            .kind());
    assertEquals(
        VeloxError.Kind.INVALID_PARAMETER,
        assertThrows(VeloxError.class, () -> VeloxSettings.builder().watchTimeoutSecs(301).build()).kind());
    assertEquals(
        VeloxError.Kind.INVALID_PARAMETER,
        assertThrows(VeloxError.class, () -> VeloxSettings.builder().configPollIntervalMs(0).build()).kind());
    assertEquals(
        VeloxError.Kind.INVALID_PARAMETER,
        assertThrows(VeloxError.class, () -> VeloxSettings.builder().retryRead(fastRetry(0)).build()).kind());
  }

  // ============================================================================
  // K2：注册生命周期（register → 自动心跳 → 幂等 deregister → 404 终态停任务 → persist_failed → close）
  // ============================================================================

  @Test
  void k2LifecycleAgainstMockRegistry() throws Exception {
    try (E2eMocks.MockRegistry reg = E2eMocks.MockRegistry.start()) {
      StubLogger logger = new StubLogger();
      VeloxSettings settings =
          VeloxSettings.builder()
              .registryEndpoint(reg.baseUrl)
              .heartbeatTtlSecs(3)
              .heartbeatIntervalSecs(1)
              .retryRead(fastRetry(5))
              .retryWrite(fastRetry(1))
              .build();
      VeloxClient client = VeloxClient.ofSettings(settings);
      client.setLogger(logger);

      Lifecycle.InstanceHandle h =
          client.register(
              RegistryTypes.RegisterRequest.of("k2-svc", "127.0.0.1", 9100)
                  .withMetadata("zone", "az1"));
      assertTrue(logger.has(ClientLogger.ClientEvent.REGISTER_OK));

      List<RegistryTypes.InstanceView> listed = client.listInstances("k2-svc", true);
      assertEquals(1, listed.size());
      assertEquals(h.id(), listed.get(0).id);
      assertEquals("az1", listed.get(0).metadata.get("zone"));

      // 自动心跳
      assertTrue(
          waitUntil(
              3000,
              () ->
                  reg.recordedRequests().stream()
                      .anyMatch(r -> "PUT".equals(r.method()) && r.path().endsWith("/heartbeat"))),
          "应观察到自动心跳 PUT");

      // 显式 deregister 幂等
      assertEquals(RegistryTypes.DeregisterOutcome.DEREGISTERED, client.deregister(h));
      int before = reg.requestCount();
      assertEquals(RegistryTypes.DeregisterOutcome.ALREADY_DEREGISTERED, client.deregister(h));
      assertEquals(before, reg.requestCount(), "本地幂等 deregister 不应发请求");

      // 心跳 404 终态停止心跳任务
      Lifecycle.InstanceHandle h2 =
          client.register(RegistryTypes.RegisterRequest.of("k2-svc", "127.0.0.1", 9101));
      reg.setHeartbeat404(true);
      assertTrue(
          waitUntil(3000, () -> logger.hasDetail("terminal: instance_not_found")),
          "心跳 404 应发 E3 终态事件");
      reg.setHeartbeat404(false);

      // 写失败 persist_failed 快速失败（1 次请求 + E5）
      reg.setPersistFailed(true);
      int beforeFail = reg.requestCount();
      VeloxError err =
          assertThrows(
              VeloxError.class,
              () -> client.register(RegistryTypes.RegisterRequest.of("k2-svc", "127.0.0.1", 9102)));
      assertEquals(VeloxError.Kind.API, err.kind());
      assertEquals("persist_failed", err.code());
      assertEquals(500, err.status());
      assertEquals(1, reg.requestCount() - beforeFail);
      assertTrue(logger.has(ClientLogger.ClientEvent.WRITE_FAIL_FAST));
      reg.setPersistFailed(false);

      client.deregister(h2);
      client.close();
      VeloxError closedErr = assertThrows(VeloxError.class, client::listServices);
      assertEquals(VeloxError.Kind.CLOSED, closedErr.kind());
    }
  }

  // ============================================================================
  // K3：服务发现与降级（缓存命中 / 故障只读降级 / NoSnapshot / 恢复刷新）
  // ============================================================================

  @Test
  void k3DiscoveryCacheDegradeAndRecovery() throws Exception {
    try (E2eMocks.MockRegistry reg = E2eMocks.MockRegistry.start()) {
      reg.setServiceInstances(
          "k3-svc", List.of(E2eMocks.instance("i-1", "k3-svc", "10.0.0.1", 9000, Map.of())));
      StubLogger logger = new StubLogger();
      VeloxSettings settings =
          VeloxSettings.builder()
              .registryEndpoint(reg.baseUrl)
              .retryRead(fastRetry(1))
              .snapshotCache(VeloxSettings.SnapshotCacheSetting.enabled(0, 0))
              .build();
      try (VeloxClient client = VeloxClient.ofSettings(settings)) {
        client.setLogger(logger);
        assertEquals(List.of("k3-svc"), client.listServices());

        Snapshot<List<RegistryTypes.InstanceView>> live =
            client.listInstancesCached("k3-svc", true);
        assertFalse(live.degraded);
        assertEquals(1, live.data.size());

        reg.setUnavailable(true);
        Thread.sleep(5);
        Snapshot<List<RegistryTypes.InstanceView>> degraded =
            client.listInstancesCached("k3-svc", true);
        assertTrue(degraded.degraded);
        assertEquals("10.0.0.1", degraded.data.get(0).address);
        assertTrue(logger.has(ClientLogger.ClientEvent.DEGRADED_READ));

        VeloxError noSnap =
            assertThrows(VeloxError.class, () -> client.listInstancesCached("never-cached", true));
        assertEquals(VeloxError.Kind.NO_SNAPSHOT, noSnap.kind());

        reg.setUnavailable(false);
        reg.setServiceInstances(
            "k3-svc", List.of(E2eMocks.instance("i-2", "k3-svc", "10.0.0.2", 9001, Map.of())));
        List<RegistryTypes.InstanceView> refreshed = client.refreshInstances("k3-svc", true);
        assertEquals("10.0.0.2", refreshed.get(0).address);
      }
    }
  }

  // ============================================================================
  // K4：Watch 订阅（首轮快照 / 空转不回调 / 变更回调 / 503 重连无缝恢复）
  // ============================================================================

  @Test
  void k4WatchSessionAgainstMockRegistry() throws Exception {
    try (E2eMocks.MockRegistry reg = E2eMocks.MockRegistry.start()) {
      reg.setServiceInstances(
          "k4-svc", List.of(E2eMocks.instance("i-1", "k4-svc", "10.0.0.1", 9000, Map.of())));
      StubLogger logger = new StubLogger();
      VeloxSettings settings =
          VeloxSettings.builder()
              .registryEndpoint(reg.baseUrl)
              .watchTimeoutSecs(1)
              .watchRequestMarginMs(1000)
              .retryRead(fastRetry(5))
              .build();
      try (VeloxClient client = VeloxClient.ofSettings(settings)) {
        client.setLogger(logger);
        List<Long> indices = new CopyOnWriteArrayList<>();
        WatchSession session = client.watch(ev -> indices.add(ev.index));

        assertTrue(waitUntil(3000, () -> indices.contains(1L)), "首轮应回调 index=1");

        // 空转超过 1s 超时窗口不应重复回调
        Thread.sleep(1300);
        assertEquals(1, indices.size(), "空转不应回调");

        // 变更唤醒回调 index=2
        reg.setServiceInstances(
            "k4-svc",
            List.of(
                E2eMocks.instance("i-1", "k4-svc", "10.0.0.1", 9000, Map.of()),
                E2eMocks.instance("i-2", "k4-svc", "10.0.0.2", 9001, Map.of())));
        assertTrue(waitUntil(2000, () -> indices.contains(2L)), "变更应回调 index=2");

        // 503 断线重连（E8）+ 恢复后补发故障期变更 index=3
        reg.setUnavailable(true);
        assertTrue(
            waitUntil(3000, () -> logger.has(ClientLogger.ClientEvent.WATCH_RECONNECT)),
            "watch 断线应触发 E8");
        reg.setServiceInstances("k4-svc", List.of());
        reg.setUnavailable(false);
        assertTrue(waitUntil(3000, () -> indices.contains(3L)), "恢复后应回调 index=3");

        session.stop();
      }
    }
  }

  // ============================================================================
  // K5：配置读取与轮询（整读/单键/404/429 退避消化与超限/poll 首回调+去重+停止）
  // ============================================================================

  @Test
  void k5ConfigReadRateLimitAndPoll() throws Exception {
    try (E2eMocks.MockConfig cfg = E2eMocks.MockConfig.start()) {
      cfg.setValue("app", "timeout", "{\"ms\":500}");
      cfg.setValue("app", "flag", "true");
      VeloxSettings settings =
          VeloxSettings.builder()
              .configEndpoint(cfg.baseUrl)
              .retryRead(fastRetry(5))
              .build();
      try (VeloxClient client = VeloxClient.ofSettings(settings)) {
        ConfigApi.NamespaceValues ns = client.getConfig("app");
        assertEquals(500, ns.get("timeout").get("ms").asInt());
        JsonNode flag = client.getConfigKey("app", "flag");
        assertTrue(flag.asBoolean());

        VeloxError notFound =
            assertThrows(VeloxError.class, () -> client.getConfigKey("app", "missing"));
        assertEquals("config_not_found", notFound.code());

        // 429 ×2 → 退避消化（3 次请求）
        int before = cfg.requestCount();
        cfg.failNext429(2);
        assertTrue(client.getConfigKey("app", "flag").asBoolean());
        assertEquals(3, cfg.requestCount() - before);

        // 429 ×10 → 5 次后返回最后错误
        before = cfg.requestCount();
        cfg.failNext429(10);
        VeloxError rateErr = assertThrows(VeloxError.class, () -> client.getConfig("app"));
        assertEquals("too_many_requests", rateErr.code());
        assertEquals(429, rateErr.status());
        assertEquals(5, cfg.requestCount() - before);
        cfg.failNext429(0);

        // poll：首回调 + 去重 + 变更回调 + 停止 + 非法间隔拒绝
        List<ConfigApi.NamespaceValues> snapshots = new CopyOnWriteArrayList<>();
        ConfigApi.PollHandle poll = client.configPoll("app", 100, (n, v) -> snapshots.add(v));
        assertTrue(waitUntil(2000, () -> !snapshots.isEmpty()));
        Thread.sleep(350);
        assertEquals(1, snapshots.size(), "相同值不重复回调");

        cfg.setValue("app", "flag", "false");
        assertTrue(waitUntil(2000, () -> snapshots.size() == 2));
        poll.stop();
        Thread.sleep(150);
        int stoppedAt = cfg.requestCount();
        Thread.sleep(350);
        assertEquals(stoppedAt, cfg.requestCount(), "stop 后不再轮询");

        assertThrows(VeloxError.class, () -> client.configPoll("app", 0, (n, v) -> {}));
      }
    }
  }

  // ============================================================================
  // K6：Mesh 代理、错误模型与扩展点（路径拼接 / 默认头与注入头 / 不重试 / Api vs UnknownResponse / 超时）
  // ============================================================================

  @Test
  void k6MeshInvokeErrorModelAndHeaderInjection() throws IOException {
    try (E2eMocks.MockMesh mesh = E2eMocks.MockMesh.start()) {
      mesh.setDefault(new E2eMocks.MeshSpec(200, "application/json", "{\"hello\":\"world\"}", 0));
      mesh.setService(
          "bad",
          new E2eMocks.MeshSpec(
              404,
              "application/json",
              "{\"code\":\"no_healthy_instance\",\"message\":\"no healthy instance\"}",
              0));
      mesh.setService(
          "raw", new E2eMocks.MeshSpec(502, "text/html", "<html>bad gateway</html>", 0));
      mesh.setService(
          "slow", new E2eMocks.MeshSpec(200, "application/json", "{\"ok\":true}", 800));

      VeloxSettings settings =
          VeloxSettings.builder()
              .meshEndpoint(mesh.baseUrl)
              .defaultHeader("X-Tenant", "t1")
              .requestTimeoutMs(2000)
              .build();
      try (VeloxClient client = VeloxClient.ofSettings(settings)) {
        client.setHeaderInjector(
            (ctx, headers) -> {
              headers.put(
                  "Traceparent", "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01");
              headers.put("X-Inject-Target", ctx.target().toString());
            });

        MeshApi.MeshResponse resp = client.invoke(MeshApi.MeshRequest.get("greeter", "api/v1/hello"));
        assertEquals(200, resp.status);
        assertEquals("world", resp.json().get("hello").asText());

        E2eMocks.RecordedRequest rec = mesh.recordedRequests().get(0);
        assertEquals("/proxy/greeter/api/v1/hello", rec.path());
        assertEquals(List.of("t1"), rec.headers().get("X-tenant"));
        assertEquals(List.of("mesh"), rec.headers().get("X-inject-target"));
        assertTrue(rec.headers().containsKey("Traceparent"));

        // velox JSON 错误 → Api 且默认不重试（1 次请求）
        int before = mesh.requestCount();
        VeloxError apiErr =
            assertThrows(VeloxError.class, () -> client.invoke(MeshApi.MeshRequest.get("bad", "")));
        assertEquals(VeloxError.Kind.API, apiErr.kind());
        assertEquals("no_healthy_instance", apiErr.code());
        assertEquals(404, apiErr.status());
        assertEquals(1, mesh.requestCount() - before);

        // 非 JSON → UnknownResponse
        VeloxError rawErr =
            assertThrows(
                VeloxError.class, () -> client.invoke(MeshApi.MeshRequest.get("raw", "x")));
        assertEquals(VeloxError.Kind.UNKNOWN_RESPONSE, rawErr.kind());
        assertEquals(502, rawErr.status());
      }

      // 慢响应 + 短超时 → Transport
      VeloxSettings slowSettings =
          VeloxSettings.builder().meshEndpoint(mesh.baseUrl).requestTimeoutMs(200).build();
      try (VeloxClient slowClient = VeloxClient.ofSettings(slowSettings)) {
        VeloxError timeoutErr =
            assertThrows(
                VeloxError.class, () -> slowClient.invoke(MeshApi.MeshRequest.get("slow", "")));
        assertEquals(VeloxError.Kind.TRANSPORT, timeoutErr.kind());
      }
    }
  }
}
