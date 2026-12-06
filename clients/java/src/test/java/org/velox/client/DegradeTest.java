package org.velox.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;

/** 快照缓存与降级（S4/AC-3③/AC-9①/TC-22 口径）。 */
class DegradeTest {

  private VeloxClient cachedClient(TestServer srv, long maxStalenessSecs) throws IOException {
    return VeloxClient.ofSettings(
        VeloxSettings.builder()
            .registryEndpoint(srv.baseUrl)
            .retryRead(new RetryPolicy(1, 1, 2, false))
            .snapshotCache(VeloxSettings.SnapshotCacheSetting.enabled(0, maxStalenessSecs))
            .build());
  }

  /** 二次读取命中快照 + 显式刷新生效（S4①②/AC-3③）。 */
  @Test
  void snapshotCacheHitAndRefresh() throws IOException {
    try (TestServer srv = TestServer.start();
        VeloxClient c = cachedClient(srv, 30)) {
      AtomicInteger hits = TestServer.counter();
      srv.route("/api/v1/registry/services/svc/instances", (m, ex) -> {
        hits.incrementAndGet();
        TestServer.send(ex, 200,
            "[{\"id\":\"i1\",\"service\":\"svc\",\"address\":\"127.0.0.1\",\"port\":9001,"
                + "\"metadata\":{},\"seconds_since_heartbeat\":1,\"healthy\":true}]");
      });
      var first = c.listInstancesCached("svc", true);
      assertFalse(first.degraded);
      assertEquals(1, first.data.size());
      var second = c.listInstancesCached("svc", true);
      assertFalse(second.degraded);
      assertEquals(first.fetchedAtMs, second.fetchedAtMs, "二次读命中快照");
      assertEquals(1, hits.get(), "live 只打 1 次");
      c.refreshInstances("svc", true);
      assertEquals(2, hits.get(), "显式刷新强制 live");
    }
  }

  /** live 失败且有缓存 → 降级快照带标识 + E4（S4③/AC-9①）。 */
  @Test
  void degradedRead() throws Exception {
    try (TestServer srv = TestServer.start()) {
      AtomicInteger hits = TestServer.counter();
      srv.route("/api/v1/registry/services/svc/instances", (m, ex) -> {
        if (hits.incrementAndGet() > 1) {
          TestServer.send(ex, 500, "{\"code\":\"persist_failed\",\"message\":\"down\"}");
          return;
        }
        TestServer.send(ex, 200,
            "[{\"id\":\"i1\",\"service\":\"svc\",\"address\":\"127.0.0.1\",\"port\":9001,"
                + "\"metadata\":{},\"seconds_since_heartbeat\":1,\"healthy\":true}]");
      });
      // max_staleness=0：仅「拉取时刻」内命中 → 第二次读必触发 live → live 失败 → 降级。
      VeloxClient c = cachedClient(srv, 0);
      AtomicReference<String> events = new AtomicReference<>("");
      c.setLogger((event, detail) -> events.getAndUpdate(s -> s + event.stableName() + ";"));
      c.listInstancesCached("svc", true);
      Thread.sleep(10); // 确保缓存条目年龄 > 0
      var got = c.listInstancesCached("svc", true);
      assertTrue(got.degraded, "降级标识必须为 true");
      assertEquals(1, got.data.size());
      assertTrue(events.get().contains("E4_degraded_read"), events.get());
      c.close();
    }
  }

  /** live 失败且无缓存 → NoSnapshot 明确错误（TC-22）。 */
  @Test
  void noSnapshot() throws IOException {
    try (TestServer srv = TestServer.start();
        VeloxClient c = cachedClient(srv, 30)) {
      srv.route("/api/v1/registry/services/svc/instances", (m, ex) ->
          TestServer.send(ex, 500, "{\"code\":\"persist_failed\",\"message\":\"down\"}"));
      VeloxError err = assertThrows(VeloxError.class, () -> c.listInstancesCached("svc", true));
      assertEquals(VeloxError.Kind.NO_SNAPSHOT, err.kind());
    }
  }

  /** 未启用缓存时 cached API 拒绝（语义规格 §8②）。 */
  @Test
  void cacheDisabled() throws IOException {
    try (TestServer srv = TestServer.start();
        VeloxClient c =
            VeloxClient.ofSettings(
                VeloxSettings.builder().registryEndpoint(srv.baseUrl)
                    .retryRead(new RetryPolicy(1, 1, 2, false)).build())) {
      VeloxError err = assertThrows(VeloxError.class, () -> c.listInstancesCached("svc", true));
      assertEquals(VeloxError.Kind.INVALID_PARAMETER, err.kind());
    }
  }

  /** healthy 过滤参数拼装（服务端 ?healthy=true 过滤；S3 契约口径）。 */
  @Test
  void healthyFilterQuery() throws IOException {
    try (TestServer srv = TestServer.start();
        VeloxClient c = cachedClient(srv, 30)) {
      AtomicReference<String> query = new AtomicReference<>("");
      srv.route("/api/v1/registry/services/svc/instances", (m, ex) -> {
        query.set(ex.getRequestURI().getRawQuery());
        TestServer.send(ex, 200, "[]");
      });
      c.listInstances("svc", true);
      assertEquals("healthy=true", query.get());
      c.listInstances("svc", false);
      assertTrue(query.get() == null || query.get().isEmpty(), "healthyOnly=false 不带过滤参数");
    }
  }
}
