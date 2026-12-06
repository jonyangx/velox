package org.velox.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.fasterxml.jackson.databind.JsonNode;
import com.sun.net.httpserver.HttpExchange;
import java.io.IOException;
import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;
import org.velox.client.configcenter.ConfigApi;

/** 配置读取/轮询（S6/AC-5 口径）与 mesh 调用（S7/AC-6 口径）；mock HTTP 服务。 */
class ConfigMeshTest {

  private VeloxClient client(TestServer srv) throws IOException {
    return VeloxClient.ofSettings(
        VeloxSettings.builder()
            .registryEndpoint(srv.baseUrl)
            .configEndpoint(srv.baseUrl)
            .meshEndpoint(srv.baseUrl)
            .retryRead(new RetryPolicy(1, 1, 2, false))
            .build());
  }

  /** ns 整读 + 单键一致；JSON 值原样保真（S6①/TC-11）。 */
  @Test
  void getConfigAndKey() throws IOException {
    try (TestServer srv = TestServer.start();
        VeloxClient c = client(srv)) {
      srv.route(
          "/api/v1/config/app",
          (m, ex) ->
              TestServer.send(
                  ex, 200, "{\"str\":\"hello\",\"num\":42,\"obj\":{\"a\":1},\"bool\":true}"));
      srv.route("/api/v1/config/app/num", (m, ex) -> TestServer.send(ex, 200, "42"));
      var vals = c.getConfig("app");
      assertEquals("hello", vals.get("str").asText());
      assertEquals(42, vals.get("num").asInt());
      assertEquals(1, vals.get("obj").get("a").asInt());
      JsonNode key = c.getConfigKey("app", "num");
      assertEquals(42, key.asInt());
      // 404 config_not_found 透传稳定 code（TC-14①）
      srv.route("/api/v1/config/nope", (m, ex) ->
          TestServer.send(ex, 404, "{\"code\":\"config_not_found\",\"message\":\"missing\"}"));
      VeloxError err = assertThrows(VeloxError.class, () -> c.getConfig("nope"));
      assertEquals("config_not_found", err.code());
      // 参数校验
      assertThrows(VeloxError.class, () -> c.getConfig(" "));
      assertThrows(VeloxError.class, () -> c.getConfigKey("app", " "));
    }
  }

  /** 首次立即回调 + 值变化才回调 + stop 退出（S6②/TC-13）。 */
  @Test
  void configPollFirstImmediateAndChange() throws Exception {
    try (TestServer srv = TestServer.start();
        VeloxClient c = client(srv)) {
      AtomicInteger version = new AtomicInteger(0);
      srv.route(
          "/api/v1/config/app",
          (m, ex) -> TestServer.send(ex, 200, "{\"v\":" + version.get() + "}"));
      List<Integer> values = new java.util.concurrent.CopyOnWriteArrayList<>();
      ConfigApi.PollHandle h = c.configPoll("app", 50, (ns, vals) -> values.add(vals.get("v").asInt()));
      waitFor(() -> values.size() >= 1, 1500);
      version.set(1); // 值变化 → 下一轮触发回调
      waitFor(() -> !values.isEmpty() && values.get(values.size() - 1) == 1, 1500);
      Thread.sleep(200);
      int last = values.get(values.size() - 1);
      long sameCount = values.stream().filter(v -> v == last).count();
      assertEquals(1, sameCount, "值不变不回调 " + values);
      h.stop();
      h.stop(); // 幂等
    }
  }

  /** 间隔 ≤0 构造期拒绝（TC-14②）。 */
  @Test
  void validatePollIntervalMs() throws IOException {
    try (TestServer srv = TestServer.start();
        VeloxClient c = client(srv)) {
      assertThrows(VeloxError.class, () -> c.configPoll("app", 0, (ns, v) -> {}));
    }
  }

  /** URL 拼装（纯函数；S7②）。 */
  @Test
  void meshUrl() {
    assertEquals("http://127.0.0.1:8100/proxy/svc",
        VeloxClient.meshUrl("http://127.0.0.1:8100", "svc", ""));
    assertEquals("http://127.0.0.1:8100/proxy/svc",
        VeloxClient.meshUrl("http://127.0.0.1:8100/", "svc", ""));
    assertEquals("http://127.0.0.1:8100/proxy/svc/greeting",
        VeloxClient.meshUrl("http://127.0.0.1:8100", "svc", "greeting"));
    assertEquals("http://127.0.0.1:8100/proxy/svc/greeting",
        VeloxClient.meshUrl("http://127.0.0.1:8100", "svc", "/greeting"));
    assertEquals("http://127.0.0.1:8100/proxy/svc/echo/deep",
        VeloxClient.meshUrl("http://127.0.0.1:8100", "svc", "echo/deep"));
  }

  /** 2xx 透传 / velox 契约错误 / 非契约 UnknownResponse / 默认不重试（S7/AC-6）。 */
  @Test
  void meshInvoke() throws IOException {
    try (TestServer srv = TestServer.start();
        VeloxClient c = client(srv)) {
      AtomicInteger counted = TestServer.counter();
      srv.route("/proxy/greeting", (m, ex) -> TestServer.send(ex, 200, "{\"msg\":\"hi\"}"));
      srv.route("/proxy/veloxerr", (m, ex) ->
          TestServer.send(ex, 502, "{\"code\":\"service_not_found\",\"message\":\"no healthy\"}"));
      srv.route("/proxy/raw", (m, ex) -> TestServer.send(ex, 503, "upstream html crash"));
      srv.route("/proxy/counted", (m, ex) -> {
        counted.incrementAndGet();
        TestServer.send(ex, 500, "{\"code\":\"storage_internal_error\",\"message\":\"down\"}");
      });
      var resp = c.invoke(org.velox.client.mesh.MeshApi.MeshRequest.get("greeting", ""));
      assertEquals(200, resp.status);
      assertEquals("{\"msg\":\"hi\"}", resp.text());
      assertEquals("hi", resp.json().get("msg").asText());
      VeloxError err = assertThrows(VeloxError.class,
          () -> c.invoke(org.velox.client.mesh.MeshApi.MeshRequest.get("veloxerr", "")));
      assertEquals(VeloxError.Kind.API, err.kind());
      assertEquals("service_not_found", err.code());
      assertEquals(502, err.status());
      VeloxError err2 = assertThrows(VeloxError.class,
          () -> c.invoke(org.velox.client.mesh.MeshApi.MeshRequest.get("raw", "")));
      assertEquals(VeloxError.Kind.UNKNOWN_RESPONSE, err2.kind());
      assertEquals(503, err2.status());
      assertThrows(VeloxError.class,
          () -> c.invoke(org.velox.client.mesh.MeshApi.MeshRequest.get("counted", "")));
      assertEquals(1, counted.get(), "mesh 默认不重试");
      assertThrows(VeloxError.class,
          () -> c.invoke(org.velox.client.mesh.MeshApi.MeshRequest.get("", "")));
    }
  }

  /** mesh 策略可调大（设置表「构造参数可调大」）。 */
  @Test
  void meshRetryConfigurable() throws IOException {
    try (TestServer srv = TestServer.start()) {
      AtomicInteger hits = TestServer.counter();
      srv.route("/proxy/counted", (m, ex) -> {
        if (hits.incrementAndGet() <= 2) {
          TestServer.send(ex, 500, "{\"code\":\"storage_internal_error\",\"message\":\"down\"}");
        } else {
          TestServer.send(ex, 200, "ok");
        }
      });
      try (VeloxClient c =
          VeloxClient.ofSettings(
              VeloxSettings.builder()
                  .meshEndpoint(srv.baseUrl)
                  .retryMesh(new RetryPolicy(3, 1, 2, false))
                  .build())) {
        var resp = c.invoke(org.velox.client.mesh.MeshApi.MeshRequest.get("counted", ""));
        assertEquals(200, resp.status);
        assertEquals(3, hits.get());
      }
    }
  }

  /** 注入点覆盖三类 target（S9/AC-8②）。 */
  @Test
  void headerInjectionCoversAllTargets() throws IOException {
    try (TestServer srv = TestServer.start();
        VeloxClient c = client(srv)) {
      List<String> targets = new java.util.concurrent.CopyOnWriteArrayList<>();
      c.setHeaderInjector((ctx, headers) -> {
        targets.add(ctx.target() + "/" + ctx.operation());
        headers.put("x-injected", "yes");
      });
      srv.route("/api/v1/registry/services", (m, ex) -> {
        assertNotNull(TestServer.header(ex, "x-injected"));
        TestServer.send(ex, 200, "[]");
      });
      srv.route("/api/v1/config/app", (m, ex) -> {
        assertNotNull(TestServer.header(ex, "x-injected"));
        TestServer.send(ex, 200, "{\"k\":1}");
      });
      srv.route("/proxy/svc", (m, ex) -> {
        assertNotNull(TestServer.header(ex, "x-injected"));
        TestServer.send(ex, 200, "pong");
      });
      c.listServices();
      c.getConfig("app");
      c.invoke(org.velox.client.mesh.MeshApi.MeshRequest.get("svc", ""));
      for (String want : List.of("registry/list_services", "config/get_config", "mesh/mesh_invoke")) {
        assertTrue(targets.contains(want), "missing " + want + " in " + targets);
      }
    }
  }

  /** 默认不注入任何头（AC-8③）+ 默认 header 按序生效。 */
  @Test
  void noInjectionByDefaultAndDefaultHeaders() throws IOException {
    try (TestServer srv = TestServer.start()) {
      AtomicInteger injected = TestServer.counter();
      AtomicInteger tenant = TestServer.counter();
      srv.route("/api/v1/registry/services", (m, ex) -> {
        if (TestServer.header(ex, "x-injected") != null) {
          injected.incrementAndGet();
        }
        if ("acme".equals(TestServer.header(ex, "x-tenant"))) {
          tenant.incrementAndGet();
        }
        TestServer.send(ex, 200, "[]");
      });
      try (VeloxClient c =
          VeloxClient.ofSettings(
              VeloxSettings.builder()
                  .registryEndpoint(srv.baseUrl)
                  .defaultHeader("x-tenant", "acme")
                  .build())) {
        c.listServices();
        assertEquals(0, injected.get(), "默认零注入");
        assertEquals(1, tenant.get(), "默认 header 生效");
      }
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
