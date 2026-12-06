package org.velox.client.watch;

import com.fasterxml.jackson.databind.JsonNode;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicBoolean;
import org.velox.client.ClientLogger;
import org.velox.client.HeaderInjector;
import org.velox.client.VeloxClient;
import org.velox.client.VeloxError;
import org.velox.client.registry.RegistryTypes;
import org.velox.client.registry.RegistryTypes.InstanceView;
import org.velox.client.registry.RegistryTypes.WatchResponse;

/** watch 长轮询订阅（FR-4/AC-4 四分支；语义规格 §4 冻结口径）。 */
public final class WatchSession {

  /** 变更事件（响应内 index + 全量服务快照）。 */
  public static final class ChangeEvent {
    /** 服务端全局版本号。 */
    public final long index;
    /** 服务名 → 实例列表。 */
    public final Map<String, List<InstanceView>> services;

    public ChangeEvent(long index, Map<String, List<InstanceView>> services) {
      this.index = index;
      this.services = services;
    }
  }

  /** watch 回调（消费主形态；index 变化才触发）。 */
  public interface WatchCallback {
    void onChange(ChangeEvent event);
  }

  private final VeloxClient client;
  private final List<WatchCallback> callbacks = new CopyOnWriteArrayList<>();
  private final AtomicBoolean stopped = new AtomicBoolean(false);
  private final Thread loopThread;

  /** SPI：仅由 VeloxClient.watch 构造。 */
  public WatchSession(VeloxClient client) {
    this.client = client;
    this.loopThread =
        VeloxClient.daemonThread("velox-watch", () -> sessionLoop(client, this));
    client.registerBackgroundThread(loopThread);
    loopThread.start();
  }

  /** 注册回调（跨语言主形态；重复注册的回调各自触发）。 */
  public void onChange(WatchCallback cb) {
    callbacks.add(cb);
  }

  /** 优雅退出长轮询任务（幂等）。 */
  public void stop() {
    if (stopped.compareAndSet(false, true)) {
      loopThread.interrupt();
    }
  }

  boolean isStopped() {
    return stopped.get();
  }

  void dispatch(ChangeEvent event) {
    for (WatchCallback cb : callbacks) {
      cb.onChange(event);
    }
  }

  /** 纯函数：watch timeout 钳制（>300 → 300；<1 → 1；语义规格 §4 冻结）。 */
  public static long clampWatchTimeout(long requestedSecs) {
    return Math.max(1, Math.min(requestedSecs, 300));
  }

  /** 纯函数：是否回调（index 变化才回调；首轮未通知 → 回调）。 */
  public static boolean shouldNotify(boolean hasNotified, long lastNotified, long respIndex) {
    return !hasNotified || lastNotified != respIndex;
  }

  /**
   * 会话主循环（四分支状态机）：首轮缺省 index 立即快照 → 循环带 index 长轮询
   * （timeout_secs 钳制 ≤300 后发出）→ 响应内 index 纠正本地游标 → 空转不回调、
   * index 变化才回调 → 失败按读退避重建（E8）并从最后 index 恢复 → stop/close 退出。
   */
  private static void sessionLoop(VeloxClient client, WatchSession session) {
    long timeoutSecs = clampWatchTimeout(client.settings().watchTimeoutSecs);
    long httpTimeoutMs = client.settings().watchHttpTimeoutMs();
    Long cursor = null;
    Long lastNotified = null;
    int attempt = 0;
    while (!session.isStopped() && !client.isClosed() && !Thread.currentThread().isInterrupted()) {
      StringBuilder url =
          new StringBuilder(client.settings().registryEndpoint)
              .append("/api/v1/registry/watch?timeout_secs=").append(timeoutSecs);
      if (cursor != null) {
        url.append("&index=").append(cursor);
      }
      VeloxClient.ExecResult resp;
      try {
        resp =
            client.executeWithRetry(
                "GET",
                url.toString(),
                HeaderInjector.InjectTarget.REGISTRY,
                "watch",
                null,
                null,
                client.settings().retryRead,
                java.time.Duration.ofMillis(httpTimeoutMs));
      } catch (VeloxError err) {
        attempt++;
        client.emit(
            ClientLogger.ClientEvent.WATCH_RECONNECT,
            "attempt=" + attempt + " cursor=" + cursor + " error=" + err.describe());
        if (session.backoffSleep(client, attempt)) {
          continue;
        }
        return;
      }
      if (!VeloxClient.isSuccess(resp.status())) {
        attempt++;
        VeloxError verr = VeloxClient.normalizeError(resp.status(), resp.body());
        client.emit(
            ClientLogger.ClientEvent.WATCH_RECONNECT,
            "attempt=" + attempt + " cursor=" + cursor + " error=" + verr.describe());
        if (session.backoffSleep(client, attempt)) {
          continue;
        }
        return;
      }
      attempt = 0;
      WatchResponse parsed;
      try {
        parsed = parseWatch(resp.body());
      } catch (IOException e) {
        // 响应非合法 JSON：按读退避重建（与传输失败同路径，E8）。
        attempt++;
        client.emit(
            ClientLogger.ClientEvent.WATCH_RECONNECT,
            "attempt=" + attempt + " cursor=" + cursor + " error=invalid JSON response");
        if (session.backoffSleep(client, attempt)) {
          continue;
        }
        return;
      }
      // 以响应内 index 纠正本地游标（无窗口丢失）。
      cursor = parsed.index;
      if (shouldNotify(lastNotified != null, lastNotified == null ? 0 : lastNotified,
          parsed.index)) {
        lastNotified = parsed.index;
        session.dispatch(new ChangeEvent(parsed.index, parsed.services));
      }
      // 空转 200：不回调，回到下一轮。
    }
  }

  private static WatchResponse parseWatch(byte[] body) throws IOException {
    JsonNode tree = VeloxClient.JSON.readTree(body);
    WatchResponse resp = new WatchResponse();
    resp.index = tree.path("index").asLong(0);
    JsonNode services = tree.path("services");
    if (services.isObject()) {
      java.util.Iterator<Map.Entry<String, JsonNode>> it = services.fields();
      while (it.hasNext()) {
        Map.Entry<String, JsonNode> e = it.next();
        List<InstanceView> list = new ArrayList<>();
        if (e.getValue().isArray()) {
          for (JsonNode n : e.getValue()) {
            try {
              list.add(VeloxClient.JSON.treeToValue(n, RegistryTypes.InstanceView.class));
            } catch (IOException ignored) {
              // 单条实例解析失败跳过（不中断会话）
            }
          }
        }
        resp.services.put(e.getKey(), list);
      }
    }
    return resp;
  }

  /** 退避等待（stop/close 即中断；返回是否继续会话）。 */
  private boolean backoffSleep(VeloxClient client, int attempt) {
    long ms = client.settings().retryRead.delayMs(attempt);
    long deadline = System.currentTimeMillis() + ms;
    while (!isStopped() && !client.isClosed() && !Thread.currentThread().isInterrupted()
        && System.currentTimeMillis() < deadline) {
      try {
        Thread.sleep(Math.min(100, Math.max(deadline - System.currentTimeMillis(), 1)));
      } catch (InterruptedException e) {
        Thread.currentThread().interrupt();
        return false;
      }
    }
    return !isStopped() && !client.isClosed() && !Thread.currentThread().isInterrupted();
  }
}
