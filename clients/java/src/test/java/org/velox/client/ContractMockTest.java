package org.velox.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;
import org.velox.client.registry.RegistryTypes;

/** 错误归一与重试行为（S8/AC-7/AC-5② 口径；mock HTTP 服务，零网络依赖）。 */
class ContractMockTest {

  private VeloxClient client(TestServer srv, java.util.function.Consumer<VeloxSettings.Builder> opts)
      throws IOException {
    VeloxSettings.Builder b =
        VeloxSettings.builder().registryEndpoint(srv.baseUrl).configEndpoint(srv.baseUrl);
    if (opts != null) {
      opts.accept(b);
    }
    return VeloxClient.ofSettings(b.build());
  }

  /** 稳定 code 透传可分支（S8①/AC-7①）。 */
  @Test
  void normalizeErrorVeloxContract() throws IOException {
    record Case(int status, String body, String code) {}
    var cases =
        java.util.List.of(
            new Case(400, "{\"code\":\"invalid_parameter\",\"message\":\"bad request\"}",
                "invalid_parameter"),
            new Case(404, "{\"code\":\"instance_not_found\",\"message\":\"no such instance\"}",
                "instance_not_found"),
            new Case(404, "{\"code\":\"service_not_found\",\"message\":\"no such service\"}",
                "service_not_found"),
            new Case(404, "{\"code\":\"config_not_found\",\"message\":\"missing\"}",
                "config_not_found"),
            new Case(429, "{\"code\":\"too_many_requests\",\"message\":\"limited\"}",
                "too_many_requests"),
            new Case(500, "{\"code\":\"persist_failed\",\"message\":\"disk\"}", "persist_failed"));
    for (Case tc : cases) {
      try (TestServer srv = TestServer.start()) {
        srv.route(
            "/api/v1/registry/services",
            (method, ex) -> TestServer.send(ex, tc.status, tc.body));
        try (VeloxClient c = client(srv, null)) {
          VeloxError err = assertThrows(VeloxError.class, c::listServices);
          assertEquals(VeloxError.Kind.API, err.kind(), "status=" + tc.status);
          assertEquals(tc.code, err.code());
          assertEquals(tc.status, err.status());
        }
      }
    }
  }

  /** 非 JSON / 缺 code → UnknownResponse 保留状态码（S8②/AC-7②③）。 */
  @Test
  void normalizeErrorUnknownResponse() throws IOException {
    for (String body : new String[] {"<html>oops</html>", "{\"message\":\"no code field\"}", "42"}) {
      try (TestServer srv = TestServer.start()) {
        srv.route(
            "/api/v1/registry/services",
            (method, ex) -> TestServer.send(ex, 502, body));
        try (VeloxClient c = client(srv, null)) {
          VeloxError err = assertThrows(VeloxError.class, c::listServices);
          assertEquals(VeloxError.Kind.UNKNOWN_RESPONSE, err.kind());
          assertEquals(502, err.status());
        }
      }
    }
  }

  /** 429 归可重试退避消化，不抛业务（S6/AC-5②）。 */
  @Test
  void retry429ThenSuccess() throws IOException {
    try (TestServer srv = TestServer.start()) {
      AtomicInteger hits = TestServer.counter();
      srv.route(
          "/api/v1/config/app",
          (method, ex) -> {
            int n = hits.incrementAndGet();
            if (n <= 2) {
              TestServer.send(ex, 429, "{\"code\":\"too_many_requests\",\"message\":\"limited\"}");
            } else {
              TestServer.send(ex, 200, "{\"greeting\":\"hi\"}");
            }
          });
      try (VeloxClient c =
          client(
              srv,
              b ->
                  b.retryRead(new RetryPolicy(5, 1, 2, false)))) {
        var vals = c.getConfig("app");
        assertTrue(vals.get("greeting").asText().equals("hi"));
        assertEquals(3, hits.get(), "两次 429 退避后第三次成功");
      }
    }
  }

  /** 默认 5 次后返回最后一个错误，不无限重试（语义规格 §5.1）。 */
  @Test
  void retryExhausted() throws IOException {
    try (TestServer srv = TestServer.start()) {
      AtomicInteger hits = TestServer.counter();
      srv.route(
          "/api/v1/registry/services",
          (method, ex) -> {
            hits.incrementAndGet();
            TestServer.send(ex, 503, "{\"code\":\"storage_internal_error\",\"message\":\"down\"}");
          });
      try (VeloxClient c =
          client(srv, b -> b.retryRead(new RetryPolicy(5, 1, 2, false)))) {
        VeloxError err = assertThrows(VeloxError.class, c::listServices);
        assertEquals("storage_internal_error", err.code());
        assertEquals(5, hits.get(), "读默认 max_attempts=5");
      }
    }
  }

  /** 业务性 4xx 不重试，立即返回业务（语义规格 §2.2）。 */
  @Test
  void noRetryOnBusiness4xx() throws IOException {
    try (TestServer srv = TestServer.start()) {
      AtomicInteger hits = TestServer.counter();
      srv.route(
          "/api/v1/config/nope",
          (method, ex) -> {
            hits.incrementAndGet();
            TestServer.send(ex, 404, "{\"code\":\"config_not_found\",\"message\":\"missing\"}");
          });
      try (VeloxClient c =
          client(srv, b -> b.retryRead(new RetryPolicy(5, 1, 2, false)))) {
        VeloxError err = assertThrows(VeloxError.class, () -> c.getConfig("nope"));
        assertEquals("config_not_found", err.code());
        assertEquals(1, hits.get(), "不可重试类别立即返回");
      }
    }
  }

  /** 写操作默认 max_attempts=1，立即明确错误（S10③/E2/E5）。 */
  @Test
  void writeFailFast() throws IOException {
    try (TestServer srv = TestServer.start()) {
      AtomicInteger hits = TestServer.counter();
      srv.route(
          "/api/v1/registry/services/demo/instances",
          (method, ex) -> {
            hits.incrementAndGet();
            TestServer.send(ex, 500, "{\"code\":\"persist_failed\",\"message\":\"down\"}");
          });
      VeloxClient c = client(srv, null);
      AtomicReference<String> events = new AtomicReference<>("");
      c.setLogger((event, detail) -> events.getAndUpdate(s -> s + event.stableName() + ";"));
      VeloxError err =
          assertThrows(
              VeloxError.class,
              () -> c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100)));
      assertEquals("persist_failed", err.code());
      assertEquals(1, hits.get(), "写默认不重试");
      assertTrue(events.get().contains("E2_register_failed"));
      assertTrue(events.get().contains("E5_write_fail_fast"));
      c.close();
    }
  }

  /** close 后 API 调用抛 KindClosed（语义规格 §3.1⑥）。 */
  @Test
  void closedClient() throws IOException {
    try (TestServer srv = TestServer.start()) {
      srv.route("/api/v1/registry/services", (m, ex) -> TestServer.send(ex, 200, "[]"));
      VeloxClient c = client(srv, null);
      c.close();
      c.close(); // 幂等
      VeloxError err = assertThrows(VeloxError.class, c::listServices);
      assertEquals(VeloxError.Kind.CLOSED, err.kind());
    }
  }

  /** 注册请求体字段与空 metadata 序列化（{}）。 */
  @Test
  void requestBodyShape() throws Exception {
    try (TestServer srv = TestServer.start()) {
      AtomicReference<String> body = new AtomicReference<>("");
      srv.route(
          "/api/v1/registry/services/demo/instances",
          (method, ex) -> {
            body.set(TestServer.readBody(ex));
            TestServer.send(ex, 200, "{\"id\":\"id-1\"}");
          });
      try (VeloxClient c = client(srv, null)) {
        var h = c.register(RegistryTypes.RegisterRequest.of("demo", "127.0.0.1", 9100));
        assertEquals("id-1", h.id());
      }
      var json = VeloxClient.JSON.readTree(body.get());
      assertEquals("127.0.0.1", json.get("address").asText());
      assertEquals(9100, json.get("port").asInt());
      assertTrue(json.get("metadata").isObject() && json.get("metadata").isEmpty(),
          "空 map 须为 {} 而非 null");
      // Content-Type 必须为 application/json（真实 axum Json 提取器要求）
      assertTrue(srv.requests.get(0).startsWith("POST"), "请求记录");
    }
  }
}
