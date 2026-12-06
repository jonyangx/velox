/**
 * 服务发现（FR-3/AC-3；语义规格 §8）：单次查询 + 可选快照缓存与降级读。
 * 函数形态接收 VeloxClient（SPI：settings/emit/doJson 公开于 client.ts）。
 */
import {VeloxError} from "./errors.js";
import {ClientEvent} from "./logger.js";
import {InjectTarget} from "./headers.js";
import type {VeloxClient} from "./client.js";
import {Snapshot, nowMs} from "./snapshot.js";
import type {InstanceView} from "./registry.js";

/** 服务名列表（GET /api/v1/registry/services）。 */
export async function listServices(c: VeloxClient): Promise<string[]> {
  const resp = await c.doJson<unknown>("GET",
      `${c.settings.registryEndpoint}/api/v1/registry/services`,
      InjectTarget.Registry, "list_services", undefined, c.settings.retryRead);
  return Array.isArray(resp) ? resp.map((v) => String(v)) : [];
}

/** 实例列表原始读取（healthyOnly=true 走服务端 ?healthy=true 过滤）。 */
export async function listInstancesRaw(c: VeloxClient, service: string, healthyOnly: boolean):
    Promise<InstanceView[]> {
  if (!service || service.trim() === "") {
    throw VeloxError.invalidParameter("service", "must not be empty");
  }
  let url = `${c.settings.registryEndpoint}/api/v1/registry/services/${service}/instances`;
  if (healthyOnly) {
    url += "?healthy=true";
  }
  const resp = await c.doJson<unknown>("GET", url, InjectTarget.Registry, "list_instances",
      undefined, c.settings.retryRead);
  return Array.isArray(resp) ? (resp as InstanceView[]) : [];
}

/**
 * 带缓存的实例列表（AC-3③ / AC-9① 降级语义；需启用 snapshot_cache）。
 * 年龄 ≤ max_staleness → 命中快照（degraded=false）；超龄先试 live 刷新，
 * live 失败且有缓存 → 降级快照（degraded=true + E4）；无缓存 → Kind.NoSnapshot 错误。
 */
export async function listInstancesCached(
  c: VeloxClient,
  service: string,
  healthyOnly: boolean,
): Promise<Snapshot<InstanceView[]>> {
  const cacheSetting = c.settings.snapshotCache;
  if (!cacheSetting.enabled) {
    throw VeloxError.invalidParameter("snapshot_cache",
        "cache disabled: use listInstances instead");
  }
  const cacheKey = `${service}?healthy=${healthyOnly}`;
  const maxStalenessMs = cacheSetting.maxStalenessSecs * 1000;
  const entry = c.discoveryCache.get(cacheKey);
  if (entry && nowMs() - entry.fetchedAtMs <= maxStalenessMs) {
    return {data: entry.data, degraded: false, fetchedAtMs: entry.fetchedAtMs};
  }
  let data: InstanceView[];
  try {
    data = await listInstancesRaw(c, service, healthyOnly);
  } catch (err) {
    const stale = c.discoveryCache.get(cacheKey);
    if (stale) {
      const detail = err instanceof VeloxError ? err.describe() : String(err);
      c.emit(ClientEvent.DegradedRead,
          `service=${service} age_ms=${nowMs() - stale.fetchedAtMs} trigger=${detail}`);
      return {data: stale.data, degraded: true, fetchedAtMs: stale.fetchedAtMs};
    }
    throw VeloxError.noSnapshot(c.settings.registryEndpoint);
  }
  c.discoveryCache.put(cacheKey, data);
  return {data, degraded: false, fetchedAtMs: nowMs()};
}

/** 显式刷新（AC-3③「可显式刷新」）：强制 live 拉取并更新缓存。 */
export async function refreshInstances(
  c: VeloxClient,
  service: string,
  healthyOnly: boolean,
): Promise<InstanceView[]> {
  const data = await listInstancesRaw(c, service, healthyOnly);
  if (c.settings.snapshotCache.enabled) {
    c.discoveryCache.put(`${service}?healthy=${healthyOnly}`, data);
  }
  return data;
}
