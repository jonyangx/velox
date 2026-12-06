package veloxclient

import (
	"context"
	"net/http"
	"strconv"
)

// Discovery 侧 API 由 Client 承载；本文件实现服务发现与快照缓存（语义规格 §8）。

// ListServices 服务名列表（GET /api/v1/registry/services；读操作重试策略）。
func (c *Client) ListServices(ctx context.Context) ([]string, error) {
	if err := c.ensureOpen(); err != nil {
		return nil, err
	}
	var services []string
	url := c.settings.RegistryEndpoint + "/api/v1/registry/services"
	if err := c.doJSON(ctx, http.MethodGet, url, TargetRegistry, "list_services", nil,
		c.settings.RetryRead, 0, &services); err != nil {
		return nil, err
	}
	return services, nil
}

// ListInstances 实例列表（GET .../instances；healthyOnly=true 走服务端 ?healthy=true 过滤）。
func (c *Client) ListInstances(ctx context.Context, service string, healthyOnly bool) ([]InstanceView, error) {
	instances, verr := c.listInstancesRaw(ctx, service, healthyOnly)
	if verr != nil {
		return nil, verr
	}
	return instances, nil
}

func (c *Client) listInstancesRaw(ctx context.Context, service string, healthyOnly bool) ([]InstanceView, *VeloxError) {
	if err := c.ensureOpen(); err != nil {
		return nil, err.(*VeloxError)
	}
	if isBlank(service) {
		return nil, invalidParam("service", "must not be empty")
	}
	var instances []InstanceView
	url := c.settings.RegistryEndpoint + "/api/v1/registry/services/" + service + "/instances"
	if healthyOnly {
		url += "?healthy=true"
	}
	if verr := c.doJSON(ctx, http.MethodGet, url, TargetRegistry, "list_instances", nil,
		c.settings.RetryRead, 0, &instances); verr != nil {
		return nil, verr
	}
	return instances, nil
}

// ListInstancesCached 带缓存的实例列表（AC-3③ / AC-9① 降级语义；需启用 SnapshotCache）。
//
// 年龄 ≤ max_staleness → 命中快照（degraded=false）；超龄先试 live 刷新，
// live 失败且有缓存 → 降级快照（degraded=true + E4）；无缓存 → KindNoSnapshot 错误。
func (c *Client) ListInstancesCached(ctx context.Context, service string, healthyOnly bool) (Snapshot[[]InstanceView], error) {
	if err := c.ensureOpen(); err != nil {
		return Snapshot[[]InstanceView]{}, err
	}
	if !c.settings.SnapshotCache.Enabled {
		return Snapshot[[]InstanceView]{}, invalidParam("snapshot_cache", "cache disabled: use ListInstances instead")
	}
	cacheKey := service + "?healthy=" + boolText(healthyOnly)
	maxStalenessMs := c.settings.SnapshotCache.MaxStalenessSecs * 1000
	if entry, ok := c.discoveryCache().get(cacheKey); ok && entry.ageMs(nowMs()) <= maxStalenessMs {
		return Snapshot[[]InstanceView]{Data: entry.data, Degraded: false, FetchedAtMs: entry.fetchedAtMs}, nil
	}
	data, verr := c.listInstancesRaw(ctx, service, healthyOnly)
	if verr != nil {
		if entry, ok := c.discoveryCache().get(cacheKey); ok {
			c.emit(EventDegradedRead, "service="+service+" age_ms="+uintText(entry.ageMs(nowMs()))+
				" trigger="+describe(verr))
			return Snapshot[[]InstanceView]{Data: entry.data, Degraded: true, FetchedAtMs: entry.fetchedAtMs}, nil
		}
		return Snapshot[[]InstanceView]{}, noSnapshotError(c.settings.RegistryEndpoint)
	}
	c.discoveryCache().put(cacheKey, data)
	return Snapshot[[]InstanceView]{Data: data, Degraded: false, FetchedAtMs: nowMs()}, nil
}

// RefreshInstances 显式刷新（AC-3③「可显式刷新」）：强制 live 拉取并更新缓存。
func (c *Client) RefreshInstances(ctx context.Context, service string, healthyOnly bool) ([]InstanceView, error) {
	if err := c.ensureOpen(); err != nil {
		return nil, err
	}
	data, verr := c.listInstancesRaw(ctx, service, healthyOnly)
	if verr != nil {
		return nil, verr
	}
	if c.settings.SnapshotCache.Enabled {
		c.discoveryCache().put(service+"?healthy="+boolText(healthyOnly), data)
	}
	return data, nil
}

func boolText(v bool) string {
	if v {
		return "true"
	}
	return "false"
}

func uintText(v uint64) string {
	return strconv.FormatUint(v, 10)
}

// discoveryCache 惰性初始化的发现缓存（per Client 一份）。
func (c *Client) discoveryCache() *snapshotCache[[]InstanceView] {
	c.discoveryOnce.Do(func() {
		c.cache = newSnapshotCache[[]InstanceView]()
	})
	return c.cache
}
