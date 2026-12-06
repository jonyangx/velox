package org.velox.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.HashMap;
import java.util.Map;
import org.junit.jupiter.api.Test;

/** 设置表（语义规格 §1.1）：默认值 / 校验 / 地址优先级（TC-17 三态口径）。 */
class VeloxSettingsTest {

  @Test
  void defaults() {
    VeloxSettings s = VeloxSettings.builder().build();
    assertEquals("http://127.0.0.1:8300", s.registryEndpoint);
    assertEquals("http://127.0.0.1:8200", s.configEndpoint);
    assertEquals("http://127.0.0.1:8100", s.meshEndpoint);
    assertEquals(30, s.heartbeatTtlSecs);
    assertEquals(10, s.heartbeatIntervalSecs); // ttl/3（AC-2⑤）
    assertEquals(5000, s.requestTimeoutMs);
    assertEquals(30, s.watchTimeoutSecs);
    assertEquals(5000, s.watchRequestMarginMs);
    assertEquals(30000, s.configPollIntervalMs);
    assertEquals(35000, s.watchHttpTimeoutMs());
    assertEquals(5, s.retryRead.maxAttempts);
    assertEquals(500, s.retryRead.baseDelayMs);
    assertEquals(8000, s.retryRead.maxDelayMs);
    assertTrue(s.retryRead.jitter);
    assertEquals(1, s.retryWrite.maxAttempts);
    assertEquals(1, s.retryMesh.maxAttempts);
  }

  @Test
  void intervalDefaults() {
    Map<Long, Long> cases = Map.of(30L, 10L, 6L, 2L, 3L, 1L, 2L, 1L, 1L, 1L);
    cases.forEach(
        (ttl, want) -> {
          VeloxSettings s = VeloxSettings.builder().heartbeatTtlSecs(ttl).build();
          assertEquals(want, s.heartbeatIntervalSecs, "ttl=" + ttl);
        });
  }

  @Test
  void addressPriorityExplicitOverEnvOverDefault() {
    Map<String, String> env =
        Map.of("VELOX_CLIENT__REGISTRY_ENDPOINT", "http://10.0.0.1:9000");
    // env > 默认
    VeloxSettings s =
        VeloxSettings.builderWithEnv(env::get).build();
    assertEquals("http://10.0.0.1:9000", s.registryEndpoint);
    // 构造参数 > env（TC-17③）
    VeloxSettings s2 =
        VeloxSettings.builderWithEnv(env::get)
            .registryEndpoint("http://10.9.9.9:7000")
            .build();
    assertEquals("http://10.9.9.9:7000", s2.registryEndpoint);
    // 无 env 无参数 → 默认
    VeloxSettings s3 =
        VeloxSettings.builderWithEnv(k -> null).build();
    assertEquals("http://127.0.0.1:8300", s3.registryEndpoint);
  }

  @Test
  void trailingSlashTrimmed() {
    VeloxSettings s = VeloxSettings.builder().meshEndpoint("http://127.0.0.1:8100/").build();
    assertEquals("http://127.0.0.1:8100", s.meshEndpoint);
  }

  @Test
  void invalidParamsRejected() {
    assertThrows(VeloxError.class, () -> VeloxSettings.builder().heartbeatTtlSecs(0).build());
    assertThrows(
        VeloxError.class,
        () ->
            VeloxSettings.builder().heartbeatTtlSecs(6).heartbeatIntervalSecs(6).build());
    assertThrows(
        VeloxError.class,
        () ->
            VeloxSettings.builder().heartbeatTtlSecs(6).heartbeatIntervalSecs(0).build());
    assertThrows(VeloxError.class, () -> VeloxSettings.builder().requestTimeoutMs(0).build());
    assertThrows(VeloxError.class, () -> VeloxSettings.builder().watchTimeoutSecs(0).build());
    assertThrows(VeloxError.class, () -> VeloxSettings.builder().watchTimeoutSecs(301).build());
    assertThrows(VeloxError.class, () -> VeloxSettings.builder().configPollIntervalMs(0).build());
    assertThrows(VeloxError.class, () -> VeloxSettings.builder().registryEndpoint("not-a-url").build());
    assertThrows(VeloxError.class, () -> VeloxSettings.builder().configEndpoint("ftp://x").build());
    assertThrows(VeloxError.class, () -> VeloxSettings.builder().meshEndpoint("http://").build());
    assertThrows(
        VeloxError.class,
        () -> VeloxSettings.builder().retryRead(new RetryPolicy(0, 1, 1, false)).build());
    // 错误类别必须为 INVALID_PARAMETER
    VeloxError err =
        assertThrows(
            VeloxError.class,
            () -> VeloxSettings.builder().heartbeatTtlSecs(0).build());
    assertEquals(VeloxError.Kind.INVALID_PARAMETER, err.kind());
  }

  @Test
  void headerInfluenceDefaults() {
    VeloxSettings s = VeloxSettings.builder().defaultHeader("x-tenant", "acme").build();
    assertEquals(new HashMap<>(Map.of("x-tenant", "acme")), s.defaultHeadersMap());
    assertFalse(s.snapshotCache.enabled);
  }
}
