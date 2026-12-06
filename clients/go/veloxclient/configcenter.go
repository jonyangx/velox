package veloxclient

import (
	"context"
	"encoding/json"
	"net/http"
	"reflect"
	"sync"
	"time"
)

// NamespaceValues namespace 整读结果（key → JSON 值原样保真，TC-11）。
type NamespaceValues map[string]json.RawMessage

// ConfigPollCallback 配置轮询回调（值变化时触发；首次立即触发一次）。
type ConfigPollCallback interface {
	OnConfigChange(namespace string, values NamespaceValues)
}

// ConfigPollCallbackFunc 函数适配器。
type ConfigPollCallbackFunc func(namespace string, values NamespaceValues)

// OnConfigChange 实现 ConfigPollCallback。
func (f ConfigPollCallbackFunc) OnConfigChange(namespace string, values NamespaceValues) {
	f(namespace, values)
}

// pollHandle 轮询句柄（Stop 优雅退出；幂等）。
type pollHandle struct {
	stopCh   chan struct{}
	stopOnce sync.Once
}

// Stop 停止轮询任务。
func (h *pollHandle) Stop() {
	h.stopOnce.Do(func() { close(h.stopCh) })
}

// ValidatePollIntervalMs 纯函数：轮询间隔校验（≤0 构造期拒绝，语义规格 §5.2）。
// Go 侧 uint64 无负值；0 即非法。
func ValidatePollIntervalMs(intervalMs uint64) error {
	if intervalMs == 0 {
		return invalidParam("config_poll_interval_ms", "must be > 0")
	}
	return nil
}

// GetConfig namespace 整读（GET /api/v1/config/{ns}；JSON 值原样保真；
// 429 too_many_requests 归可重试退避消化，404 config_not_found 透传稳定 code）。
func (c *Client) GetConfig(ctx context.Context, namespace string) (NamespaceValues, error) {
	if err := c.ensureOpen(); err != nil {
		return nil, err
	}
	if isBlank(namespace) {
		return nil, invalidParam("namespace", "must not be empty")
	}
	var values NamespaceValues
	url := c.settings.ConfigEndpoint + "/api/v1/config/" + namespace
	if err := c.doJSON(ctx, http.MethodGet, url, TargetConfig, "get_config", nil,
		c.settings.RetryRead, 0, &values); err != nil {
		return nil, err
	}
	return values, nil
}

// GetConfigKey 单键读取（GET /api/v1/config/{ns}/{key}；返回 JSON 原样字节）。
func (c *Client) GetConfigKey(ctx context.Context, namespace, key string) (json.RawMessage, error) {
	if err := c.ensureOpen(); err != nil {
		return nil, err
	}
	if isBlank(namespace) {
		return nil, invalidParam("namespace", "must not be empty")
	}
	if isBlank(key) {
		return nil, invalidParam("key", "must not be empty")
	}
	var value json.RawMessage
	url := c.settings.ConfigEndpoint + "/api/v1/config/" + namespace + "/" + key
	if err := c.doJSON(ctx, http.MethodGet, url, TargetConfig, "get_config_key", nil,
		c.settings.RetryRead, 0, &value); err != nil {
		return nil, err
	}
	return value, nil
}

// ConfigPoll 配置轮询 helper（首次立即回调；值与上次不同（JSON 相等比较）才再回调；
// intervalMs > 0 校验；不依赖任何服务端 watch 能力，语义规格 §5.2）。
func (c *Client) ConfigPoll(ctx context.Context, namespace string, intervalMs uint64,
	cb ConfigPollCallback) (*pollHandle, error) {
	if err := c.ensureOpen(); err != nil {
		return nil, err
	}
	if err := ValidatePollIntervalMs(intervalMs); err != nil {
		return nil, err
	}
	h := &pollHandle{stopCh: make(chan struct{})}
	c.wg.Add(1)
	go c.pollLoop(ctx, namespace, intervalMs, cb, h)
	return h, nil
}

func (c *Client) pollLoop(ctx context.Context, namespace string, intervalMs uint64,
	cb ConfigPollCallback, h *pollHandle) {
	defer c.wg.Done()
	var last NamespaceValues
	for {
		select {
		case <-h.stopCh:
			return
		case <-c.closeCh:
			return
		case <-ctx.Done():
			return
		default:
		}
		// 拉取失败按读重试策略已在传输层消化；仍失败则本轮放弃，下轮再试。
		if values, err := c.GetConfig(ctx, namespace); err == nil {
			if last == nil || !namespaceValuesEqual(last, values) {
				last = values
				cb.OnConfigChange(namespace, values)
			}
		}
		select {
		case <-h.stopCh:
			return
		case <-c.closeCh:
			return
		case <-ctx.Done():
			return
		case <-time.After(time.Duration(intervalMs) * time.Millisecond):
		}
	}
}

// namespaceValuesEqual JSON 值语义相等比较（对象键序无关；与 Rust serde Value 相等一致）。
func namespaceValuesEqual(a, b NamespaceValues) bool {
	if len(a) != len(b) {
		return false
	}
	for k, av := range a {
		bv, ok := b[k]
		if !ok {
			return false
		}
		var avAny, bvAny interface{}
		if json.Unmarshal(av, &avAny) != nil || json.Unmarshal(bv, &bvAny) != nil {
			return false
		}
		if !reflect.DeepEqual(avAny, bvAny) {
			return false
		}
	}
	return true
}
