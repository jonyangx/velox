package veloxclient

import (
	"context"
	"net/http"
	"strconv"
	"sync"
	"sync/atomic"
	"time"
)

// RegisterRequest 注册请求（POST /api/v1/registry/services/{name}/instances）。
type RegisterRequest struct {
	// Service 服务名（URL 路径段）。
	Service string
	// Address 通告地址。
	Address string
	// Port 通告端口。
	Port uint16
	// Metadata 自由元数据。
	Metadata map[string]string
}

// NewRegisterRequest 便捷构造（metadata 为空）。
func NewRegisterRequest(service, address string, port uint16) RegisterRequest {
	return RegisterRequest{Service: service, Address: address, Port: port, Metadata: map[string]string{}}
}

// WithMetadata 追加一条元数据。
func (r RegisterRequest) WithMetadata(key, value string) RegisterRequest {
	if r.Metadata == nil {
		r.Metadata = map[string]string{}
	}
	r.Metadata[key] = value
	return r
}

// requestBody 请求体（不含 service 路径段；空 metadata 序列化为 {} 而非 null）。
func (r RegisterRequest) requestBody() map[string]interface{} {
	md := r.Metadata
	if md == nil {
		md = map[string]string{}
	}
	return map[string]interface{}{"address": r.Address, "port": r.Port, "metadata": md}
}

// InstanceView 实例视图（registry 返回，全语言字段一致，snake_case JSON）。
type InstanceView struct {
	ID                    string            `json:"id"`
	Service               string            `json:"service"`
	Address               string            `json:"address"`
	Port                  uint16            `json:"port"`
	Metadata              map[string]string `json:"metadata"`
	SecondsSinceHeartbeat uint64            `json:"seconds_since_heartbeat"`
	Healthy               bool              `json:"healthy"`
}

// WatchResponse watch 长轮询响应（{"index":u64,"services":{...}}）。
type WatchResponse struct {
	Index    uint64                    `json:"index"`
	Services map[string][]InstanceView `json:"services"`
}

// DeregisterOutcome 注销结果（幂等口径，语义规格 §3.1）。
type DeregisterOutcome int

const (
	// Deregistered 本次调用完成注销。
	Deregistered DeregisterOutcome = iota
	// AlreadyDeregistered 已注销（本地已注销或服务端 404 instance_not_found）。
	AlreadyDeregistered
)

func (o DeregisterOutcome) String() string {
	if o == AlreadyDeregistered {
		return "already_deregistered"
	}
	return "deregistered"
}

// heartbeatState 心跳任务共享状态（pause/resume/set_interval 立即生效于下一轮）。
type heartbeatState struct {
	mu       sync.Mutex
	paused   bool
	interval time.Duration
	notify   chan struct{} // 容量 1：状态变更通知
}

func (s *heartbeatState) signal() {
	select {
	case s.notify <- struct{}{}:
	default:
	}
}

func (s *heartbeatState) setPaused(v bool) {
	s.mu.Lock()
	s.paused = v
	s.mu.Unlock()
	s.signal()
}

func (s *heartbeatState) isPaused() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.paused
}

func (s *heartbeatState) setInterval(secs uint64) {
	s.mu.Lock()
	s.interval = time.Duration(secs) * time.Second
	s.mu.Unlock()
	s.signal()
}

func (s *heartbeatState) currentInterval() time.Duration {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.interval < time.Second {
		return time.Second
	}
	return s.interval
}

// HeartbeatControl 心跳启停句柄（Q5 启停句柄）。
type HeartbeatControl struct {
	state *heartbeatState
}

// Pause 暂停心跳（已在途的一次不受影响，下一轮起生效）。
func (h HeartbeatControl) Pause() { h.state.setPaused(true) }

// Resume 恢复心跳。
func (h HeartbeatControl) Resume() { h.state.setPaused(false) }

// SetIntervalSecs 设置心跳间隔秒（立即生效于下一轮；<1 忽略）。
func (h HeartbeatControl) SetIntervalSecs(secs uint64) {
	if secs >= 1 {
		h.state.setInterval(secs)
	}
}

// IntervalSecs 当前生效的心跳间隔秒。
func (h HeartbeatControl) IntervalSecs() uint64 {
	return uint64(h.state.currentInterval() / time.Second)
}

// IsPaused 是否暂停中。
func (h HeartbeatControl) IsPaused() bool { return h.state.isPaused() }

// handleCore 已注册实例句柄内部（心跳任务与注销状态共享）。
type handleCore struct {
	id      string
	service string
	c       *Client

	state    *heartbeatState
	stopCh   chan struct{}
	stopOnce sync.Once

	deregistered atomic.Bool
}

func (h *handleCore) stopHeartbeat() {
	h.stopOnce.Do(func() { close(h.stopCh) })
}

// InstanceHandle 已注册实例句柄：ID / HeartbeatControl；显式 Deregister 是主 API。
// Go 无 GC 终结器兜底：退出兜底 = Close() 内置尽力而为注销 + 业务信号钩子（README 示例）。
type InstanceHandle struct {
	core *handleCore
}

// ID 实例标识（UUID 字符串形态）。
func (h *InstanceHandle) ID() string { return h.core.id }

// Service 所属服务名。
func (h *InstanceHandle) Service() string { return h.core.service }

// HeartbeatControl 心跳启停句柄。
func (h *InstanceHandle) HeartbeatControl() HeartbeatControl {
	return HeartbeatControl{state: h.core.state}
}

// IsDeregistered 是否已注销（幂等判定）。
func (h *InstanceHandle) IsDeregistered() bool { return h.core.deregistered.Load() }

// Deregister 注销实例（幂等：本地已注销 / 服务端 404 均 AlreadyDeregistered；语义规格 §3.1）。
func (c *Client) Deregister(ctx context.Context, h *InstanceHandle) (DeregisterOutcome, error) {
	if err := c.ensureOpen(); err != nil {
		return Deregistered, err
	}
	if h.core.deregistered.Swap(true) {
		return AlreadyDeregistered, nil
	}
	h.core.stopHeartbeat()
	url := c.settings.RegistryEndpoint + "/api/v1/registry/services/" + h.core.service + "/instances/" + h.core.id
	if err := c.doOK(ctx, http.MethodDelete, url, TargetRegistry, "deregister", c.settings.RetryWrite); err != nil {
		if err.Kind == KindApi && err.Code == "instance_not_found" {
			return AlreadyDeregistered, nil
		}
		// 注销失败：复位标记，允许显式重试（幂等语义不吞错）。
		h.core.deregistered.Store(false)
		return Deregistered, err
	}
	c.liveMu.Lock()
	delete(c.live, h.core.id)
	c.liveMu.Unlock()
	return Deregistered, nil
}

// Register 注册实例并启动内置心跳任务（间隔默认 ttl/3；重复 Register = 新实例，业务应避免）。
func (c *Client) Register(ctx context.Context, req RegisterRequest) (*InstanceHandle, error) {
	if err := c.ensureOpen(); err != nil {
		return nil, err
	}
	if isBlank(req.Service) {
		return nil, invalidParam("service", "must not be empty")
	}
	if isBlank(req.Address) {
		return nil, invalidParam("address", "must not be empty")
	}
	url := c.settings.RegistryEndpoint + "/api/v1/registry/services/" + req.Service + "/instances"
	var resp struct {
		ID string `json:"id"`
	}
	if err := c.doJSON(ctx, http.MethodPost, url, TargetRegistry, "register", req.requestBody(),
		c.settings.RetryWrite, 0, &resp); err != nil {
		c.emit(EventRegisterFailed, "service="+req.Service+" error="+describe(err))
		c.emit(EventWriteFailFast, "register failed fast")
		return nil, err
	}
	c.emit(EventRegisterOk, "service="+req.Service)

	state := &heartbeatState{
		interval: time.Duration(c.settings.HeartbeatIntervalSecs) * time.Second,
		notify:   make(chan struct{}, 1),
	}
	core := &handleCore{
		id:      resp.ID,
		service: req.Service,
		c:       c,
		state:   state,
		stopCh:  make(chan struct{}),
	}
	c.wg.Add(1)
	go core.heartbeatLoop()
	c.liveMu.Lock()
	c.live[core.id] = core
	c.liveMu.Unlock()
	return &InstanceHandle{core: core}, nil
}

// heartbeatLoop 心跳任务（Register 成功后派生）：
// 间隔默认 ttl/3；失败快速重试（退避间隔 ≤ 正常间隔）；404 instance_not_found → 停止任务（E3 终态）。
func (h *handleCore) heartbeatLoop() {
	defer h.c.wg.Done()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	go func() {
		select {
		case <-h.stopCh:
			cancel()
		case <-h.c.closeCh:
			cancel()
		case <-ctx.Done():
		}
	}()
	consecutive := 0
	for {
		interval := h.state.currentInterval()
		if h.state.isPaused() {
			// 暂停中：等待状态变更/停止信号（已在途的一次不受影响，下一轮起生效）。
			select {
			case <-h.stopCh:
				return
			case <-h.c.closeCh:
				return
			case <-h.state.notify:
				continue
			}
		}
		select {
		case <-h.stopCh:
			return
		case <-h.c.closeCh:
			return
		case <-h.state.notify:
			continue
		case <-time.After(interval):
		}
		url := h.c.settings.RegistryEndpoint + "/api/v1/registry/services/" + h.service + "/instances/" + h.id + "/heartbeat"
		err := h.c.doOK(ctx, http.MethodPut, url, TargetRegistry, "heartbeat", h.c.settings.RetryWrite)
		switch {
		case err == nil:
			if consecutive > 0 {
				h.c.emit(EventResumedRenewal, "heartbeat recovered")
				consecutive = 0
			}
		case err.Kind == KindApi && err.Code == "instance_not_found":
			// 实例已被 TTL 剔除：任务停止并发 E3 终态，业务须重新 Register。
			h.c.emit(EventHeartbeatFailedBackoff, "terminal: instance_not_found (task stopped)")
			return
		default:
			consecutive++
			h.c.emit(EventHeartbeatFailedBackoff,
				"consecutive_failures="+strconv.Itoa(consecutive)+" error="+describe(err))
			// 快速重试模式：退避间隔不超过正常心跳间隔（每个 TTL 窗口至少 2 次尝试）。
			backoff := h.c.settings.RetryRead.DelayMs(consecutive)
			capMs := uint64(interval / time.Millisecond)
			if backoff > capMs {
				backoff = capMs
			}
			select {
			case <-h.stopCh:
				return
			case <-h.c.closeCh:
				return
			case <-time.After(time.Duration(backoff) * time.Millisecond):
			}
		}
	}
}

func isBlank(s string) bool {
	for _, r := range s {
		if r != ' ' && r != '\t' && r != '\n' && r != '\r' {
			return false
		}
	}
	return true
}
