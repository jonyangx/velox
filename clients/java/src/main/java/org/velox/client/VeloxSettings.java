package org.velox.client;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.function.Function;

/**
 * 客户端设置（语义规格 §1.1 设置表冻结口径）。
 *
 * <p>地址解析优先级冻结：构造参数 &gt; 环境变量 {@code VELOX_CLIENT__*} &gt; 默认值；
 * {@code build()} 做全量校验，非法参数返回 KindInvalidParameter。
 */
public final class VeloxSettings {

  /** 快照缓存设置（默认禁用；语义规格 §1.1）。 */
  public static final class SnapshotCacheSetting {
    /** 是否启用缓存：二次读取命中快照；超过 maxStalenessSecs 触发 live 刷新，失败则降级。 */
    public final boolean enabled;
    /** 后台刷新间隔秒（0 = 未启用后台刷新；启用时须 ≥1）。 */
    public final long refreshIntervalSecs;
    /** 最大陈旧容忍秒（显式传值；推荐默认 30；0 = 仅「拉取时刻」内命中，供降级断言测试）。 */
    public final long maxStalenessSecs;

    private SnapshotCacheSetting(boolean enabled, long refreshIntervalSecs, long maxStalenessSecs) {
      this.enabled = enabled;
      this.refreshIntervalSecs = refreshIntervalSecs;
      this.maxStalenessSecs = maxStalenessSecs;
    }

    /** 禁用（默认）。 */
    public static SnapshotCacheSetting disabled() {
      return new SnapshotCacheSetting(false, 0, 0);
    }

    /** 启用缓存。 */
    public static SnapshotCacheSetting enabled(long refreshIntervalSecs, long maxStalenessSecs) {
      return new SnapshotCacheSetting(true, refreshIntervalSecs, maxStalenessSecs);
    }
  }

  /** 默认 header 键值对（按序追加）。 */
  public record Header(String name, String value) {}

  public final String registryEndpoint;
  public final String configEndpoint;
  public final String meshEndpoint;
  public final long heartbeatTtlSecs;
  public final long heartbeatIntervalSecs;
  public final long requestTimeoutMs;
  public final long watchTimeoutSecs;
  public final long watchRequestMarginMs;
  public final RetryPolicy retryRead;
  public final RetryPolicy retryWrite;
  public final RetryPolicy retryMesh;
  public final SnapshotCacheSetting snapshotCache;
  public final long configPollIntervalMs;
  public final List<Header> defaultHeaders;

  private VeloxSettings(Builder b) {
    this.registryEndpoint = b.registryEndpoint;
    this.configEndpoint = b.configEndpoint;
    this.meshEndpoint = b.meshEndpoint;
    this.heartbeatTtlSecs = b.heartbeatTtlSecs;
    this.heartbeatIntervalSecs = b.heartbeatIntervalSecs;
    this.requestTimeoutMs = b.requestTimeoutMs;
    this.watchTimeoutSecs = b.watchTimeoutSecs;
    this.watchRequestMarginMs = b.watchRequestMarginMs;
    this.retryRead = b.retryRead;
    this.retryWrite = b.retryWrite;
    this.retryMesh = b.retryMesh;
    this.snapshotCache = b.snapshotCache;
    this.configPollIntervalMs = b.configPollIntervalMs;
    this.defaultHeaders = List.copyOf(b.defaultHeaders);
  }

  /** 构造构建器。 */
  public static Builder builder() {
    return new Builder(System::getenv);
  }

  /** SPI：注入 env 查找函数的构建器（供单测验证地址解析三态，TC-17）。 */
  public static Builder builderWithEnv(java.util.function.Function<String, String> envLookup) {
    return new Builder(envLookup);
  }

  /** 构建器（未设置项走 env &gt; 默认；envLookup 可注入供测试）。 */
  public static final class Builder {
    private final Function<String, String> envLookup;
    private String registryEndpoint;
    private String configEndpoint;
    private String meshEndpoint;
    private Long heartbeatTtlSecs;
    private Long heartbeatIntervalSecs;
    private Long requestTimeoutMs;
    private Long watchTimeoutSecs;
    private Long watchRequestMarginMs;
    private RetryPolicy retryRead;
    private RetryPolicy retryWrite;
    private RetryPolicy retryMesh;
    private SnapshotCacheSetting snapshotCache = SnapshotCacheSetting.disabled();
    private Long configPollIntervalMs;
    private final List<Header> defaultHeaders = new ArrayList<>();

    private Builder(Function<String, String> envLookup) {
      this.envLookup = Objects.requireNonNull(envLookup);
    }

    public Builder registryEndpoint(String v) {
      this.registryEndpoint = v;
      return this;
    }

    public Builder configEndpoint(String v) {
      this.configEndpoint = v;
      return this;
    }

    public Builder meshEndpoint(String v) {
      this.meshEndpoint = v;
      return this;
    }

    public Builder heartbeatTtlSecs(long v) {
      this.heartbeatTtlSecs = v;
      return this;
    }

    public Builder heartbeatIntervalSecs(long v) {
      this.heartbeatIntervalSecs = v;
      return this;
    }

    public Builder requestTimeoutMs(long v) {
      this.requestTimeoutMs = v;
      return this;
    }

    public Builder watchTimeoutSecs(long v) {
      this.watchTimeoutSecs = v;
      return this;
    }

    public Builder watchRequestMarginMs(long v) {
      this.watchRequestMarginMs = v;
      return this;
    }

    public Builder retryRead(RetryPolicy v) {
      this.retryRead = v;
      return this;
    }

    public Builder retryWrite(RetryPolicy v) {
      this.retryWrite = v;
      return this;
    }

    public Builder retryMesh(RetryPolicy v) {
      this.retryMesh = v;
      return this;
    }

    public Builder snapshotCache(SnapshotCacheSetting v) {
      this.snapshotCache = v;
      return this;
    }

    public Builder configPollIntervalMs(long v) {
      this.configPollIntervalMs = v;
      return this;
    }

    /** 追加一条默认 header（按序生效）。 */
    public Builder defaultHeader(String name, String value) {
      this.defaultHeaders.add(new Header(name, value));
      return this;
    }

    /** 构建并全量校验（语义规格 §1.1 校验列）。 */
    public VeloxSettings build() {
      String reg =
          resolveEndpoint("registry_endpoint", registryEndpoint, "VELOX_CLIENT__REGISTRY_ENDPOINT",
              "http://127.0.0.1:8300", envLookup);
      String cfg =
          resolveEndpoint("config_endpoint", configEndpoint, "VELOX_CLIENT__CONFIG_ENDPOINT",
              "http://127.0.0.1:8200", envLookup);
      String mesh =
          resolveEndpoint("mesh_endpoint", meshEndpoint, "VELOX_CLIENT__MESH_ENDPOINT",
              "http://127.0.0.1:8100", envLookup);

      long ttl = heartbeatTtlSecs != null ? heartbeatTtlSecs : 30;
      if (ttl < 1) {
        throw VeloxError.invalidParameter("heartbeat_ttl_secs", "must be >= 1");
      }
      long interval;
      if (heartbeatIntervalSecs != null) {
        interval = heartbeatIntervalSecs;
        if (interval < 1 || interval >= ttl) {
          throw VeloxError.invalidParameter(
              "heartbeat_interval_secs",
              String.format("must satisfy 1 <= x < heartbeat_ttl_secs(%d), got %d", ttl, interval));
        }
      } else {
        interval = Math.max(ttl / 3, 1);
      }

      long timeoutMs = requestTimeoutMs != null ? requestTimeoutMs : 5000;
      if (timeoutMs < 1) {
        throw VeloxError.invalidParameter("request_timeout_ms", "must be >= 1");
      }
      long watchSecs = watchTimeoutSecs != null ? watchTimeoutSecs : 30;
      if (watchSecs < 1 || watchSecs > 300) {
        throw VeloxError.invalidParameter(
            "watch_timeout_secs", String.format("must satisfy 1 <= x <= 300, got %d", watchSecs));
      }
      long marginMs = watchRequestMarginMs != null ? watchRequestMarginMs : 5000;

      RetryPolicy rr = retryRead != null ? retryRead : RetryPolicy.readDefault();
      RetryPolicy rw = retryWrite != null ? retryWrite : RetryPolicy.writeDefault();
      RetryPolicy rm = retryMesh != null ? retryMesh : RetryPolicy.meshDefault();
      Map<String, RetryPolicy> policies =
          Map.of("retry_read", rr, "retry_write", rw, "retry_mesh", rm);
      policies.forEach(
          (name, policy) -> {
            if (policy.maxAttempts < 1) {
              throw VeloxError.invalidParameter(name, "max_attempts must be >= 1");
            }
          });

      SnapshotCacheSetting cache = snapshotCache != null ? snapshotCache : SnapshotCacheSetting.disabled();
      long pollMs = configPollIntervalMs != null ? configPollIntervalMs : 30000;
      if (pollMs == 0) {
        throw VeloxError.invalidParameter("config_poll_interval_ms", "must be > 0");
      }

      Builder out = this;
      out.registryEndpoint = reg;
      out.configEndpoint = cfg;
      out.meshEndpoint = mesh;
      out.heartbeatTtlSecs = ttl;
      out.heartbeatIntervalSecs = interval;
      out.requestTimeoutMs = timeoutMs;
      out.watchTimeoutSecs = watchSecs;
      out.watchRequestMarginMs = marginMs;
      out.retryRead = rr;
      out.retryWrite = rw;
      out.retryMesh = rm;
      out.snapshotCache = cache;
      out.configPollIntervalMs = pollMs;
      return new VeloxSettings(out);
    }

    /**
     * 地址解析：构造参数 &gt; 环境变量 &gt; 默认值（语义规格 §1.2 冻结）。
     * 包私有静态函数便于测试（TC-17 三态口径）。
     */
    static String resolveEndpoint(
        String name, String explicit, String envKey, String defaultVal, Function<String, String> envLookup) {
      String raw = defaultVal;
      if (explicit != null && !explicit.isEmpty()) {
        raw = explicit;
      } else {
        String env = envLookup.apply(envKey);
        if (env != null && !env.isEmpty()) {
          raw = env;
        }
      }
      java.net.URI uri;
      try {
        uri = java.net.URI.create(raw);
      } catch (IllegalArgumentException e) {
        throw VeloxError.invalidParameter(name, String.format("invalid URL '%s': %s", raw, e.getMessage()));
      }
      String scheme = uri.getScheme() == null ? "" : uri.getScheme();
      if (!"http".equals(scheme) && !"https".equals(scheme)) {
        throw VeloxError.invalidParameter(
            name, String.format("must be absolute http(s) URL, got '%s'", raw));
      }
      if (uri.getHost() == null) {
        throw VeloxError.invalidParameter(
            name, String.format("must be absolute http(s) URL, got '%s'", raw));
      }
      while (raw.endsWith("/")) {
        raw = raw.substring(0, raw.length() - 1);
      }
      return raw;
    }
  }

  /** watch HTTP 读超时毫秒（watch_timeout_secs*1000 + margin；语义规格 §4）。 */
  public long watchHttpTimeoutMs() {
    return watchTimeoutSecs * 1000 + watchRequestMarginMs;
  }

  /** 默认 header 有序 Map 视图。 */
  public Map<String, String> defaultHeadersMap() {
    Map<String, String> map = new LinkedHashMap<>();
    for (Header h : defaultHeaders) {
      map.put(h.name(), h.value());
    }
    return map;
  }
}
