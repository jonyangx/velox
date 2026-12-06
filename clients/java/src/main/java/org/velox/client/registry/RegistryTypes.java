package org.velox.client.registry;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import com.fasterxml.jackson.annotation.JsonProperty;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** registry 契约类型（服务端事实的类型化，语义规格 §3 / 02 §5.1；snake_case JSON）。 */
public final class RegistryTypes {

  private RegistryTypes() {}

  /** 注册请求（POST /api/v1/registry/services/{name}/instances）。 */
  public static final class RegisterRequest {
    /** 服务名（URL 路径段）。 */
    public final String service;
    /** 通告地址。 */
    public final String address;
    /** 通告端口。 */
    public final int port;
    /** 自由元数据（保序）。 */
    public final Map<String, String> metadata;

    private RegisterRequest(
        String service, String address, int port, Map<String, String> metadata) {
      this.service = service;
      this.address = address;
      this.port = port;
      this.metadata = metadata;
    }

    /** 便捷构造（metadata 为空）。 */
    public static RegisterRequest of(String service, String address, int port) {
      return new RegisterRequest(service, address, port, new LinkedHashMap<>());
    }

    /** 追加一条元数据（返回新实例）。 */
    public RegisterRequest withMetadata(String key, String value) {
      Map<String, String> next = new LinkedHashMap<>(metadata);
      next.put(key, value);
      return new RegisterRequest(service, address, port, next);
    }

    /** 请求体（不含 service 路径段；空 metadata 序列化为 {}）。 */
    public Map<String, Object> body() {
      Map<String, Object> map = new LinkedHashMap<>();
      map.put("address", address);
      map.put("port", port);
      map.put("metadata", metadata);
      return map;
    }
  }

  /** 实例视图（registry 返回，全语言字段一致；snake_case JSON）。 */
  @JsonIgnoreProperties(ignoreUnknown = true)
  public static final class InstanceView {
    public String id;
    public String service;
    public String address;
    public int port;
    public Map<String, String> metadata = new LinkedHashMap<>();
    /** 距上次心跳秒数（JSON 字段 seconds_since_heartbeat）。 */
    @JsonProperty("seconds_since_heartbeat")
    public long secondsSinceHeartbeat;
    /** TTL 内有心跳。 */
    public boolean healthy;
  }

  /** watch 长轮询响应（{"index":u64,"services":{...}}）。 */
  public static final class WatchResponse {
    /** 服务端全局版本号（响应内 index 纠正本地游标）。 */
    public long index;
    /** 服务名 → 实例列表。 */
    public Map<String, List<InstanceView>> services = new LinkedHashMap<>();
  }

  /** 注销结果（幂等口径，语义规格 §3.1）。 */
  public enum DeregisterOutcome {
    /** 本次调用完成注销。 */
    DEREGISTERED,
    /** 已注销（本地已注销或服务端 404 instance_not_found）。 */
    ALREADY_DEREGISTERED
  }
}
