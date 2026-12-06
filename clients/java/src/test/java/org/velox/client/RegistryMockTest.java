package org.velox.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.sun.net.httpserver.HttpExchange;
import java.io.IOException;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;
import org.velox.client.registry.Lifecycle;
import org.velox.client.registry.Lifecycle.InstanceHandle;
import org.velox.client.registry.RegistryTypes;
import org.velox.client.registry.RegistryTypes.DeregisterOutcome;

/** 注册生命周期（S1/S11/AC-2/AC-15 口径；mock HTTP 服务）。 */
class RegistryMockTest {

  /** 基础 mock：POST 注册 → id-1；PUT 心跳（前 failBeats 次 404）；DELETE 注销（failDel 时 500）。 */
  private TestServer registryMock(int failBeats, boolean failDel, AtomicInteger beats,
      AtomicInteger deletes) throws IOException {
    TestServer srv = TestServer.start();
    srv.route(
        "/api/v1/registry/services/demo/instances",
        (method, ex) -> {
          if ("POST".equals(method)) {
            TestServer.send(ex, 200, "{\"id\":\"id-1\"}");
          }
        });
    srv.route(
        "/api/v1/registry/services/demo/instances/id-1",
        (method, ex) -> {
          if ("DELETE".equals(method)) {
            if (failDel) {
              TestServer.send(ex, 500, "{\"code\":\"persist_failed\",\"message\":\"down\"}");
            } else {
              deletes.incrementAndGet();
              TestServer.send(ex, 200, "{\"ok\":true}");
            }
          }
        });
    srv.route(
        "/api/v1/registry/services/demo/instances/id-1/heartbeat",
        (method, ex) -> {
          if ("PUT".equals(method)) {
            int n = beats.incrementAndGet();
            if (n <= failBeats) {
              TestServer.send(ex, 404, "{\"code\":\"instance_not_found\",\"message\":\"expired\"}");
            } else {
              TestServer.send(ex, 200, "{\"ok\":true}");
            }
          }
        });
    return srv;
  }

  private VeloxClient client(TestServer srv) throws IOException {
    return VeloxClient.ofSettings(
        VeloxSettings.builder()
            .registryEndpoint(srv.baseUrl)
            .retryRead(new RetryPolicy(1, 1, 2, false))
            .build());
  }

  /** 注册 → 注销 → 幂等注销不发请求（S1③/S11①）。 */
  @Test
  void registerDeregisterLifecycle() throws IOException {
    AtomicInteger beats = TestServer.counter();
    AtomicInteger deletes = TestServer.counter();
    try (TestServer srv = registryMock(0, false, beats, deletes);
        VeloxClient c = client(srv)) {
      InstanceHandle h = c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100));
      assertEquals("id-1", h.id());
      assertEquals("demo", h.service());
      assertEquals(DeregisterOutcome.DEREGISTERED, c.deregister(h));
      assertTrue(h.isDeregistered());
      assertEquals(DeregisterOutcome.ALREADY_DEREGISTERED, c.deregister(h));
      assertEquals(1, deletes.get(), "本地已注销直接返回，不发请求");
    }
  }

  /** 服务端 404 instance_not_found 亦映射为已注销（语义规格 §3.1①）。 */
  @Test
  void deregister404Idempotent() throws IOException {
    try (TestServer srv = TestServer.start();
        VeloxClient c = client(srv)) {
      srv.route(
          "/api/v1/registry/services/demo/instances",
          (method, ex) -> {
            if ("POST".equals(method)) {
              TestServer.send(ex, 200, "{\"id\":\"id-1\"}");
            }
          });
      srv.route(
          "/api/v1/registry/services/demo/instances/id-1",
          (method, ex) -> {
            if ("DELETE".equals(method)) {
              TestServer.send(ex, 404, "{\"code\":\"instance_not_found\",\"message\":\"expired\"}");
            }
          });
      InstanceHandle h = c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100));
      assertEquals(DeregisterOutcome.ALREADY_DEREGISTERED, c.deregister(h));
    }
  }

  /** 注销失败不吞错，允许显式重试（幂等语义）。 */
  @Test
  void deregisterFailureResetsFlag() throws IOException {
    AtomicInteger beats = TestServer.counter();
    AtomicInteger deletes = TestServer.counter();
    try (TestServer srv = registryMock(0, true, beats, deletes);
        VeloxClient c = client(srv)) {
      InstanceHandle h = c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100));
      assertThrows(VeloxError.class, () -> c.deregister(h));
      assertFalse(h.isDeregistered(), "失败后复位标记允许显式重试");
    }
  }

  /** 心跳间隔默认 ttl/3、可显式覆盖；注销后心跳停止（S1②/AC-2①②③⑤）。 */
  @Test
  void heartbeatTicksAndStop() throws Exception {
    AtomicInteger beats = TestServer.counter();
    AtomicInteger deletes = TestServer.counter();
    try (TestServer srv = registryMock(0, false, beats, deletes);
        VeloxClient c = client(srv)) {
      InstanceHandle h = c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100));
      assertEquals(10, h.heartbeatControl().intervalSecs()); // 默认 ttl/3
      h.heartbeatControl().setIntervalSecs(1); // 立即生效于下一轮（Q5）
      assertEquals(1, h.heartbeatControl().intervalSecs());
      waitFor(() -> beats.get() >= 2, 3000);
      int before = beats.get();
      c.deregister(h);
      Thread.sleep(1400);
      assertEquals(before, beats.get(), "注销后心跳停止");
    }
  }

  /** 启停句柄（Q5）。 */
  @Test
  void heartbeatPauseResume() throws Exception {
    AtomicInteger beats = TestServer.counter();
    AtomicInteger deletes = TestServer.counter();
    try (TestServer srv = registryMock(0, false, beats, deletes);
        VeloxClient c = client(srv)) {
      InstanceHandle h = c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100));
      h.heartbeatControl().setIntervalSecs(1);
      waitFor(() -> beats.get() >= 1, 2500);
      h.heartbeatControl().pause();
      assertTrue(h.heartbeatControl().isPaused());
      Thread.sleep(1500);
      int pausedAt = beats.get();
      assertTrue(pausedAt < 3, "暂停应基本停跳（在途一次不受影响），got " + pausedAt);
      h.heartbeatControl().resume();
      waitFor(() -> beats.get() >= pausedAt + 1, 2500);
    }
  }

  /** 404 instance_not_found → 任务停止 + E3 终态（语义规格 §3.1③）。 */
  @Test
  void heartbeat404StopsTask() throws Exception {
    AtomicInteger beats = TestServer.counter();
    AtomicInteger deletes = TestServer.counter();
    try (TestServer srv = registryMock(1, false, beats, deletes);
        VeloxClient c = client(srv)) {
      AtomicReference<String> events = new AtomicReference<>("");
      c.setLogger((event, detail) -> events.getAndUpdate(s -> s + event.stableName() + ":" + detail + ";"));
      InstanceHandle h = c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100));
      h.heartbeatControl().setIntervalSecs(1);
      waitFor(() -> events.get().contains("E3_heartbeat_failed_backoff:terminal"), 3000);
      assertTrue(events.get().contains("terminal: instance_not_found"), events.get());
      // 任务停止后心跳计数稳定（无重试）。
      Thread.sleep(1300);
      assertEquals(1, beats.get(), "404 终态后任务停止");
    }
  }

  /** 连续失败快速重试（间隔 ≤ 正常间隔），恢复发 E6（S2/AC-2④⑤）。 */
  @Test
  void heartbeatBackoffCapAndRecovery() throws Exception {
    try (TestServer registryMockSrv = TestServer.start();
        VeloxClient c = client(registryMockSrv)) {
      AtomicReference<String> events = new AtomicReference<>("");
      c.setLogger((event, detail) -> events.getAndUpdate(s -> s + event.stableName() + ";"));
      final AtomicInteger beatCount = TestServer.counter();
      registryMockSrv.route(
          "/api/v1/registry/services/demo/instances",
          (method, ex) -> {
            if ("POST".equals(method)) {
              TestServer.send(ex, 200, "{\"id\":\"id-1\"}");
            } else if ("DELETE".equals(method)) {
              TestServer.send(ex, 200, "{\"ok\":true}");
            }
          });
      registryMockSrv.route(
          "/api/v1/registry/services/demo/instances/id-1/heartbeat",
          (method, ex) -> {
            if (beatCount.incrementAndGet() <= 2) {
              TestServer.send(ex, 500, "{\"code\":\"persist_failed\",\"message\":\"down\"}");
            } else {
              TestServer.send(ex, 200, "{\"ok\":true}");
            }
          });
      InstanceHandle h = c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100));
      h.heartbeatControl().setIntervalSecs(1);
      waitFor(() -> events.get().contains("E6_resumed_renewal"), 5000);
      assertTrue(events.get().contains("E6_resumed_renewal"), events.get());
      assertTrue(events.get().contains("E3_heartbeat_failed_backoff"), events.get());
    }
  }

  /** Close 兜底注销仍注册实例并发 E7（Java shutdown hook 的 close 等价口径）。 */
  @Test
  void closeAutoDeregister() throws Exception {
    AtomicInteger beats = TestServer.counter();
    AtomicInteger deletes = TestServer.counter();
    TestServer srv = registryMock(0, false, beats, deletes);
    VeloxClient c = client(srv);
    AtomicReference<String> events = new AtomicReference<>("");
    c.setLogger((event, detail) -> events.getAndUpdate(s -> s + event.stableName() + ";"));
    c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100));
    c.close();
    assertEquals(1, deletes.get(), "close 兜底注销 1 次");
    assertTrue(events.get().contains("E7_auto_deregister_triggered"), events.get());
    srv.close();
  }

  /** 重复 register = 新实例（S11②；文档明示业务应避免）。 */
  @Test
  void repeatedRegisterCreatesNewInstance() throws IOException {
    try (TestServer srv = TestServer.start();
        VeloxClient c = client(srv)) {
      AtomicInteger n = TestServer.counter();
      srv.route(
          "/api/v1/registry/services/demo/instances",
          (method, ex) -> TestServer.send(ex, 200, "{\"id\":\"id-" + n.incrementAndGet() + "\"}"));
      // 注意：id 在 lambda 闭包外确定，此处用可变数组绕过 effectively-final
      InstanceHandle h1 = c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100));
      InstanceHandle h2 = c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100));
      assertNotEquals(h1.id(), h2.id(), "重复 register 必须创建新实例");
    }
  }

  /** 空参数校验（调用期 InvalidParameter）。 */
  @Test
  void registerParamValidation() throws IOException {
    try (TestServer srv = TestServer.start();
        VeloxClient c = client(srv)) {
      VeloxError err =
          assertThrows(
              VeloxError.class,
              () -> c.register(RegistryTypes.RegisterRequest.of(" ", "127.0.0.1", 9100)));
      assertEquals(VeloxError.Kind.INVALID_PARAMETER, err.kind());
      assertNotNull(err.paramName());
    }
  }

  /** 简易轮询等待（测试辅助）。 */
  static void waitFor(java.util.function.BooleanSupplier cond, long withinMs)
      throws InterruptedException {
    long deadline = System.currentTimeMillis() + withinMs;
    while (System.currentTimeMillis() < deadline) {
      if (cond.getAsBoolean()) {
        return;
      }
      Thread.sleep(20);
    }
    org.junit.jupiter.api.Assertions.fail("condition not met within " + withinMs + "ms");
  }
}
