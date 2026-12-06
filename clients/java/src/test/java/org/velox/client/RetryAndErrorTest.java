package org.velox.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.List;
import org.junit.jupiter.api.Test;

/** 退避算法（语义规格 §2.3 冻结）与错误分类（§2.2 冻结表逐行）。 */
class RetryAndErrorTest {

  @Test
  void exponentialDelaySequence() {
    // delay_n = min(max, base × 2^(n-1))；jitter=off 精确断言（TC-19 口径）。
    RetryPolicy p = new RetryPolicy(8, 500, 8000, false);
    assertEquals(List.of(500L, 1000L, 2000L, 4000L, 8000L, 8000L, 8000L, 8000L),
        java.util.stream.LongStream.rangeClosed(1, 8).map(i -> p.delayMs((int) i)).boxed().toList());
  }

  @Test
  void exponentialDelayPureFunction() {
    assertEquals(500, RetryPolicy.exponentialDelayMs(500, 8000, 0)); // attempt < 1 钳为 1
    assertEquals(12, RetryPolicy.exponentialDelayMs(3, 8000, 3));
    assertEquals(700, RetryPolicy.exponentialDelayMs(500, 700, 2)); // min(max, …)
  }

  @Test
  void fullJitterBounds() {
    assertEquals(0, RetryPolicy.applyFullJitter(0, 0.5));
    assertEquals(250, RetryPolicy.applyFullJitter(500, 0)); // 下界 [delay/2, delay]
    assertEquals(499, RetryPolicy.applyFullJitter(500, 0.999));
    for (int i = 0; i < 200; i++) {
      long got = RetryPolicy.applyFullJitter(8000, (i % 10) / 10.0);
      assertTrue(got >= 4000 && got <= 8000, "jitter out of bounds: " + got);
    }
  }

  private VeloxError api(String code, int status) {
    return VeloxError.api(code, "m", status);
  }

  @Test
  void retryableClassification() {
    assertTrue(VeloxError.transport(TransportKind.TIMEOUT, "http://x").isRetryable());
    assertTrue(api("persist_failed", 500).isRetryable());
    assertTrue(api("too_many_requests", 429).isRetryable());
    assertFalse(api("instance_not_found", 404).isRetryable());
    assertFalse(api("invalid_parameter", 400).isRetryable());
    assertFalse(api("config_not_found", 404).isRetryable());
    assertFalse(VeloxError.unknownResponse(502, "html").isRetryable());
    assertFalse(VeloxError.invalidParameter("ttl", "must be >= 1").isRetryable());
    assertFalse(VeloxError.noSnapshot("http://x").isRetryable());
    assertFalse(VeloxError.closed().isRetryable());
  }

  @Test
  void errorInvariants() {
    VeloxError e = api("instance_not_found", 404);
    assertEquals("instance_not_found", e.code());
    assertEquals(404, e.status());
    assertFalse(e.isDegraded()); // 降级经 Snapshot.degraded 表达
    assertEquals("client closed", VeloxError.closed().getMessage());
    assertTrue(e.describe().contains("api code=instance_not_found"));
    assertEquals(VeloxError.Kind.UNKNOWN_RESPONSE, VeloxError.unknownResponse(502, "d").kind());
  }

  @Test
  void logRedaction() {
    // 日志红线（NFR-7）：敏感 header 值脱敏，普通值原样。
    assertEquals("<redacted>", ClientLogger.redactHeaderValue("Authorization", "Bearer secret"));
    assertEquals("<redacted>", ClientLogger.redactHeaderValue("x-api-key", "k-123"));
    assertEquals("t-1", ClientLogger.redactHeaderValue("X-Trace-Id", "t-1"));
    assertTrue(ClientLogger.isSensitiveHeader("SET-COOKIE"));
    assertFalse(ClientLogger.isSensitiveHeader("content-type"));
  }

  @Test
  void clientEventStableNames() {
    // E1–E8 稳定名称（NFR-4 冻结清单）。
    assertEquals("E1_register_ok", ClientLogger.ClientEvent.REGISTER_OK.stableName());
    assertEquals("E2_register_failed", ClientLogger.ClientEvent.REGISTER_FAILED.stableName());
    assertEquals("E3_heartbeat_failed_backoff",
        ClientLogger.ClientEvent.HEARTBEAT_FAILED_BACKOFF.stableName());
    assertEquals("E4_degraded_read", ClientLogger.ClientEvent.DEGRADED_READ.stableName());
    assertEquals("E5_write_fail_fast", ClientLogger.ClientEvent.WRITE_FAIL_FAST.stableName());
    assertEquals("E6_resumed_renewal", ClientLogger.ClientEvent.RESUMED_RENEWAL.stableName());
    assertEquals("E7_auto_deregister_triggered",
        ClientLogger.ClientEvent.AUTO_DEREGISTER_TRIGGERED.stableName());
    assertEquals("E8_watch_reconnect", ClientLogger.ClientEvent.WATCH_RECONNECT.stableName());
  }
}
