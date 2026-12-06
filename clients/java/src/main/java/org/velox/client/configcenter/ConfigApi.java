package org.velox.client.configcenter;

import com.fasterxml.jackson.databind.JsonNode;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.concurrent.atomic.AtomicBoolean;
import org.velox.client.HeaderInjector;
import org.velox.client.VeloxClient;
import org.velox.client.VeloxError;

/**
 * 配置读取与轮询 helper（FR-5/AC-5；语义规格 §5 冻结口径）：
 * 429 too_many_requests 归可重试退避消化；404 config_not_found 透传稳定 code；
 * poll 首次立即回调、JSON 相等比较、Stop 退出；不依赖任何服务端 watch 能力。
 */
public final class ConfigApi {

  private ConfigApi() {}

  /** namespace 整读结果（key → Jackson JsonNode，JSON 值原样保真，TC-11）。 */
  public static final class NamespaceValues {
    private final Map<String, JsonNode> values;

    NamespaceValues(Map<String, JsonNode> values) {
      this.values = values;
    }

    /** 读取 key 的 JSON 值（不存在返回 null）。 */
    public JsonNode get(String key) {
      return values.get(key);
    }

    /** 全部键。 */
    public java.util.Set<String> keys() {
      return values.keySet();
    }

    /** 与另一份值做 JSON 语义相等比较（对象键序无关；与 Rust serde Value 相等一致）。 */
    @Override
    public boolean equals(Object o) {
      if (!(o instanceof NamespaceValues other)) {
        return false;
      }
      if (values.size() != other.values.size()) {
        return false;
      }
      for (Map.Entry<String, JsonNode> e : values.entrySet()) {
        JsonNode otherVal = other.values.get(e.getKey());
        if (otherVal == null || !e.getValue().equals(otherVal)) {
          return false;
        }
      }
      return true;
    }

    @Override
    public int hashCode() {
      return values.keySet().hashCode();
    }
  }

  /** 配置轮询回调（值变化时触发；首次立即触发一次）。 */
  public interface ConfigPollCallback {
    void onConfigChange(String namespace, NamespaceValues values);
  }

  /** 轮询句柄（stop() 优雅退出；幂等）。 */
  public static final class PollHandle {
    private final AtomicBoolean stopped = new AtomicBoolean(false);
    private final Thread loopThread;

    PollHandle(Thread loopThread) {
      this.loopThread = loopThread;
    }

    /** 停止轮询任务。 */
    public void stop() {
      if (stopped.compareAndSet(false, true)) {
        loopThread.interrupt();
      }
    }

    boolean isStopped() {
      return stopped.get();
    }
  }

  /** 纯函数：轮询间隔校验（≤0 构造期拒绝，语义规格 §5.2；Java long 允许负值）。 */
  public static void validatePollIntervalMs(long intervalMs) {
    if (intervalMs <= 0) {
      throw VeloxError.invalidParameter("config_poll_interval_ms", "must be > 0");
    }
  }

  /** namespace 整读（GET /api/v1/config/{ns}；JSON 值原样保真）。 */
  public static NamespaceValues getConfig(VeloxClient client, String namespace) {
    if (namespace == null || namespace.isBlank()) {
      throw VeloxError.invalidParameter("namespace", "must not be empty");
    }
    JsonNode resp =
        client.doJson(
            "GET",
            client.settings().configEndpoint + "/api/v1/config/" + namespace,
            HeaderInjector.InjectTarget.CONFIG,
            "get_config",
            null,
            client.settings().retryRead);
    return fromJson(resp);
  }

  /** 单键读取（GET /api/v1/config/{ns}/{key}；返回 JSON 原样值）。 */
  public static JsonNode getConfigKey(VeloxClient client, String namespace, String key) {
    if (namespace == null || namespace.isBlank()) {
      throw VeloxError.invalidParameter("namespace", "must not be empty");
    }
    if (key == null || key.isBlank()) {
      throw VeloxError.invalidParameter("key", "must not be empty");
    }
    return client.doJson(
        "GET",
        client.settings().configEndpoint + "/api/v1/config/" + namespace + "/" + key,
        HeaderInjector.InjectTarget.CONFIG,
        "get_config_key",
        null,
        client.settings().retryRead);
  }

  /** 配置轮询 helper（首次立即回调；值与上次不同才再回调；intervalMs > 0 校验）。 */
  public static PollHandle configPoll(
      VeloxClient client, String namespace, long intervalMs, ConfigPollCallback cb) {
    validatePollIntervalMs(intervalMs);
    Thread loopThread =
        VeloxClient.daemonThread("velox-config-poll-" + namespace,
            () -> pollLoop(client, namespace, intervalMs, cb));
    final PollHandle handle = new PollHandle(loopThread);
    client.registerBackgroundThread(loopThread);
    loopThread.start();
    return handle;
  }

  private static void pollLoop(
      VeloxClient client, String namespace, long intervalMs, ConfigPollCallback cb) {
    NamespaceValues last = null;
    while (!Thread.currentThread().isInterrupted()) {
      // 拉取失败按读重试策略已在传输层消化；仍失败则本轮放弃，下轮再试。
      try {
        NamespaceValues values = getConfig(client, namespace);
        if (last == null || !last.equals(values)) {
          last = values;
          cb.onConfigChange(namespace, values);
        }
      } catch (VeloxError ignored) {
        // 本轮放弃（轮询容忍失败；client 已 close 时下一轮检测退出）
      }
      if (client.isClosed()) {
        return;
      }
      try {
        Thread.sleep(intervalMs);
      } catch (InterruptedException e) {
        Thread.currentThread().interrupt();
        return;
      }
    }
  }

  private static NamespaceValues fromJson(JsonNode tree) {
    Map<String, JsonNode> map = new LinkedHashMap<>();
    if (tree.isObject()) {
      Iterator<Map.Entry<String, JsonNode>> it = tree.fields();
      while (it.hasNext()) {
        Map.Entry<String, JsonNode> e = it.next();
        map.put(e.getKey(), e.getValue());
      }
    }
    return new NamespaceValues(map);
  }
}
