package org.velox.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.sun.net.httpserver.HttpExchange;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicBoolean;
import org.junit.jupiter.api.Test;
import org.velox.client.registry.RegistryTypes;
import org.velox.client.watch.WatchSession;

/** watch 四分支（S5/AC-4/TC-09 口径）；mock HTTP 服务。 */
class WatchSessionTest {

  /** TestClampWatchTimeout：timeout_secs >300 钳制 300 后发出（原值不发服务端，TC-09④）。 */
  @Test
  void clampWatchTimeout() {
    assertEquals(1, WatchSession.clampWatchTimeout(0));
    assertEquals(1, WatchSession.clampWatchTimeout(1));
    assertEquals(30, WatchSession.clampWatchTimeout(30));
    assertEquals(300, WatchSession.clampWatchTimeout(301));
    assertEquals(300, WatchSession.clampWatchTimeout(10240));
  }

  /** index 变化才回调；首轮回调（语义规格 §4③）。 */
  @Test
  void shouldNotifySemantics() {
    assertTrue(WatchSession.shouldNotify(false, 0, 7));
    assertTrue(!WatchSession.shouldNotify(true, 7, 7));
    assertTrue(WatchSession.shouldNotify(true, 7, 8));
  }

  /** watch mock：脚本驱动应答（fail/index），脚本耗尽后空转 spin index。 */
  private static final class WatchMock {
    final List<String> requests = new CopyOnWriteArrayList<>();
    private record Step(boolean fail, long index) {}
    private final List<Step> script;
    private final long spin;

    WatchMock(List<Step> script, long spin) {
      this.script = script;
      this.spin = spin;
    }

    void handle(HttpExchange ex) {
      try {
        // 模拟长轮询挂起节奏（避免「立即返回空转」热循环；客户端语义按规格实现）。
        Thread.sleep(120);
      } catch (InterruptedException e) {
        Thread.currentThread().interrupt();
      }
      String query = ex.getRequestURI().getRawQuery();
      requests.add(query == null ? "" : query);
      int n = requests.size() - 1;
      Step step = n < script.size() ? script.get(n) : new Step(false, spin);
      if (step.fail()) {
        TestServer.send(ex, 500, "{\"code\":\"persist_failed\",\"message\":\"down\"}");
        return;
      }
      Map<String, Object> instance =
          Map.of(
              "id", "i1", "service", "svc", "address", "127.0.0.1", "port", 9001,
              "metadata", Map.of(), "seconds_since_heartbeat", 1, "healthy", true);
      String body =
          "{\"index\":"
              + step.index()
              + ",\"services\":{\"svc\":["
              + VeloxClient.JSON.valueToTree(instance)
              + "]}}";
      TestServer.send(ex, 200, body);
    }
  }

  /** 首轮立即快照回调 → index 纠正 → 空转不回调（S5①③）。 */
  @Test
  void watchSessionFlow() throws Exception {
    WatchMock mock = new WatchMock(
        List.of(new WatchMock.Step(false, 1), new WatchMock.Step(false, 2)), 2);
    try (TestServer srv = TestServer.start()) {
      srv.route("/api/v1/registry/watch", (m, ex) -> mock.handle(ex));
      try (VeloxClient c =
          VeloxClient.ofSettings(
              VeloxSettings.builder()
                  .registryEndpoint(srv.baseUrl)
                  .watchTimeoutSecs(1)
                  .retryRead(new RetryPolicy(1, 1, 2, false))
                  .build())) {
        List<Long> got = new CopyOnWriteArrayList<>();
        c.watch(e -> got.add(e.index));
        waitFor(() -> got.size() >= 2, 3000);
        Thread.sleep(700); // 空转窗口
        assertEquals(List.of(1L, 2L), got, "空转 index=2 不再回调");
        // 请求序列：无 index 起步 → 游标纠正 1 → 游标纠正 2；timeout 钳制后原样携带
        assertTrue(mock.requests.size() >= 3, String.valueOf(mock.requests));
        assertEquals("timeout_secs=1", mock.requests.get(0));
        assertEquals("timeout_secs=1&index=1", mock.requests.get(1));
        assertEquals("timeout_secs=1&index=2", mock.requests.get(2));
      }
    }
  }

  /** 断线按退避重建 + 从最后已知 index 恢复（S5④/E8）。 */
  @Test
  void watchReconnectFromCursor() throws Exception {
    WatchMock mock = new WatchMock(
        List.of(
            new WatchMock.Step(false, 1),
            new WatchMock.Step(true, 0),
            new WatchMock.Step(false, 2)),
        2);
    try (TestServer srv = TestServer.start()) {
      srv.route("/api/v1/registry/watch", (m, ex) -> mock.handle(ex));
      try (VeloxClient c =
          VeloxClient.ofSettings(
              VeloxSettings.builder()
                  .registryEndpoint(srv.baseUrl)
                  .watchTimeoutSecs(1)
                  .retryRead(new RetryPolicy(1, 1, 2, false))
                  .build())) {
        List<Long> got = new CopyOnWriteArrayList<>();
        c.watch(e -> got.add(e.index));
        waitFor(() -> got.size() >= 2, 3000);
        // 失败恢复后从最后已知 index=1 续传（第 3 次请求 index=1 → 服务端返回 2）
        assertEquals("timeout_secs=1&index=1", mock.requests.get(2), String.valueOf(mock.requests));
        assertEquals(List.of(1L, 2L), got);
      }
    }
  }

  /** stop() 优雅退出长轮询任务。 */
  @Test
  void watchStop() throws Exception {
    WatchMock mock = new WatchMock(List.of(new WatchMock.Step(false, 1)), 1);
    try (TestServer srv = TestServer.start()) {
      srv.route("/api/v1/registry/watch", (m, ex) -> mock.handle(ex));
      try (VeloxClient c =
          VeloxClient.ofSettings(
              VeloxSettings.builder()
                  .registryEndpoint(srv.baseUrl)
                  .watchTimeoutSecs(1)
                  .retryRead(new RetryPolicy(1, 1, 2, false))
                  .build())) {
        WatchSession session = c.watch(e -> {});
        waitFor(() -> !mock.requests.isEmpty(), 1500);
        session.stop();
        session.stop(); // 幂等
        Thread.sleep(400); // 在途一次收尾（不受 stop 影响）
        int n = mock.requests.size();
        Thread.sleep(600); // 远超一个挂起周期
        assertEquals(n, mock.requests.size(), "stop 后不应再有新请求");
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
