package org.velox.client.discovery;

import com.fasterxml.jackson.databind.JsonNode;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ConcurrentHashMap;
import org.velox.client.ClientLogger;
import org.velox.client.HeaderInjector;
import org.velox.client.Snapshot;
import org.velox.client.VeloxClient;
import org.velox.client.VeloxError;
import org.velox.client.VeloxSettings;
import org.velox.client.registry.RegistryTypes;

/** 服务发现（FR-3/AC-3；语义规格 §8）：单次查询 + 可选快照缓存与降级读。 */
public final class Discovery {

  private final VeloxClient client;
  private final Snapshot.SnapshotCache<List<RegistryTypes.InstanceView>> cache =
      new Snapshot.SnapshotCache<>();

  /** SPI：仅由 VeloxClient 构造。 */
  public Discovery(VeloxClient client) {
    this.client = client;
  }

  /** 服务名列表（GET /api/v1/registry/services）。 */
  public List<String> listServices() {
    JsonNode resp =
        client.doJson(
            "GET",
            client.settings().registryEndpoint + "/api/v1/registry/services",
            HeaderInjector.InjectTarget.REGISTRY,
            "list_services",
            null,
            client.settings().retryRead);
    List<String> out = new ArrayList<>();
    if (resp.isArray()) {
      resp.forEach(n -> out.add(n.asText()));
    }
    return out;
  }

  /** 实例列表（GET .../instances；healthyOnly=true 走服务端 ?healthy=true 过滤）。 */
  public List<RegistryTypes.InstanceView> listInstances(String service, boolean healthyOnly) {
    return listInstancesRaw(service, healthyOnly);
  }

  private List<RegistryTypes.InstanceView> listInstancesRaw(String service, boolean healthyOnly) {
    if (service == null || service.isBlank()) {
      throw VeloxError.invalidParameter("service", "must not be empty");
    }
    String url =
        client.settings().registryEndpoint + "/api/v1/registry/services/" + service + "/instances";
    if (healthyOnly) {
      url += "?healthy=true";
    }
    JsonNode resp =
        client.doJson(
            "GET",
            url,
            HeaderInjector.InjectTarget.REGISTRY,
            "list_instances",
            null,
            client.settings().retryRead);
    try {
      return VeloxClient.JSON.treeToValue(
          resp,
          VeloxClient.JSON
              .getTypeFactory()
              .constructCollectionType(List.class, RegistryTypes.InstanceView.class));
    } catch (IOException e) {
      throw VeloxError.unknownResponse(200, "invalid instances response: " + e.getMessage());
    }
  }

  /**
   * 带缓存的实例列表（AC-3③ / AC-9① 降级语义；需启用 snapshot_cache）。
   *
   * <p>年龄 ≤ max_staleness → 命中快照（degraded=false）；超龄先试 live 刷新，
   * live 失败且有缓存 → 降级快照（degraded=true + E4）；无缓存 → KindNoSnapshot 错误。
   */
  public Snapshot<List<RegistryTypes.InstanceView>> listInstancesCached(
      String service, boolean healthyOnly) {
    VeloxSettings.SnapshotCacheSetting cacheSetting = client.settings().snapshotCache;
    if (!cacheSetting.enabled) {
      throw VeloxError.invalidParameter("snapshot_cache", "cache disabled: use listInstances instead");
    }
    String cacheKey = service + "?healthy=" + healthyOnly;
    long maxStalenessMs = cacheSetting.maxStalenessSecs * 1000;
    Snapshot.CachedEntry<List<RegistryTypes.InstanceView>> entry = cache.get(cacheKey);
    if (entry != null && entry.ageMs(Snapshot.nowMs()) <= maxStalenessMs) {
      return new Snapshot<>(entry.data, false, entry.fetchedAtMs);
    }
    List<RegistryTypes.InstanceView> data;
    try {
      data = listInstancesRaw(service, healthyOnly);
    } catch (VeloxError err) {
      Snapshot.CachedEntry<List<RegistryTypes.InstanceView>> stale = cache.get(cacheKey);
      if (stale != null) {
        client.emit(
            ClientLogger.ClientEvent.DEGRADED_READ,
            "service="
                + service
                + " age_ms="
                + stale.ageMs(Snapshot.nowMs())
                + " trigger="
                + err.describe());
        return new Snapshot<>(stale.data, true, stale.fetchedAtMs);
      }
      throw VeloxError.noSnapshot(client.settings().registryEndpoint);
    }
    cache.put(cacheKey, data);
    return new Snapshot<>(data, false, Snapshot.nowMs());
  }

  /** 显式刷新（AC-3③「可显式刷新」）：强制 live 拉取并更新缓存。 */
  public List<RegistryTypes.InstanceView> refreshInstances(String service, boolean healthyOnly) {
    List<RegistryTypes.InstanceView> data = listInstancesRaw(service, healthyOnly);
    if (client.settings().snapshotCache.enabled) {
      cache.put(service + "?healthy=" + healthyOnly, data);
    }
    return data;
  }
}
