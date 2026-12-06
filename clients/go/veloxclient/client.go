package veloxclient

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"sync"
	"sync/atomic"
	"time"
)

// Client velox 客户端（进程内库；并发安全，可多 goroutine 共享）。
type Client struct {
	settings Settings
	http     *http.Client

	mu       sync.RWMutex
	injector HeaderInjector
	logger   ClientLogger

	closeOnce sync.Once
	closeCh   chan struct{}
	closed    atomic.Bool

	// 后台任务登记（心跳/watch/poll）：Close 时统一等待结束（有界 5s）。
	wg      sync.WaitGroup
	liveMu  sync.Mutex
	live    map[string]*handleCore // 仍注册中的实例（Close 时尽力而为兜底注销）
	watches []*watchHandle
	polls   []*pollHandle

	discoveryOnce sync.Once
	cache         *snapshotCache[[]InstanceView] // 发现快照缓存（惰性初始化）
}

// NewClient 构造客户端（设置经 NewSettings 校验；HTTP 连接池在此初始化）。
func NewClient(opts ...Option) (*Client, error) {
	settings, err := NewSettings(opts...)
	if err != nil {
		return nil, err
	}
	return newClientWithSettings(settings), nil
}

// NewClientWithSettings 以既有 Settings 构造客户端（已校验的设置可直接复用）。
func NewClientWithSettings(settings Settings) *Client {
	return newClientWithSettings(settings)
}

func newClientWithSettings(settings Settings) *Client {
	return &Client{
		settings: settings,
		http:     &http.Client{},
		logger:   noopLogger{},
		closeCh:  make(chan struct{}),
		live:     make(map[string]*handleCore),
	}
}

// Settings 只读设置视图。
func (c *Client) Settings() *Settings { return &c.settings }

// SetHeaderInjector 设置 header 注入器（作用于全部出站请求；默认不注入任何头）。
func (c *Client) SetHeaderInjector(injector HeaderInjector) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.injector = injector
}

// SetLogger 设置日志钩子（默认 no-op；不接管全局日志）。
func (c *Client) SetLogger(logger ClientLogger) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if logger == nil {
		logger = noopLogger{}
	}
	c.logger = logger
}

func (c *Client) emit(event ClientEvent, detail string) {
	c.mu.RLock()
	logger := c.logger
	c.mu.RUnlock()
	logger.Event(event, detail)
}

func (c *Client) ensureOpen() error {
	if c.closed.Load() {
		return ErrClosed
	}
	return nil
}

// request 单次出站请求构造（注入点单一出口：默认头 + 调用方显式头 + 注入器；AC-8②）。
func (c *Client) request(ctx context.Context, method, url string, target InjectTarget,
	operation string, explicit http.Header, body []byte) (*http.Request, *VeloxError) {
	headers := http.Header{}
	for _, h := range c.settings.DefaultHeaders {
		headers.Set(h.Name, h.Value)
	}
	for k, vs := range explicit {
		for _, v := range vs {
			headers.Set(k, v)
		}
	}
	c.mu.RLock()
	injector := c.injector
	c.mu.RUnlock()
	if injector != nil {
		injector.Inject(&InjectContext{Target: target, Operation: operation}, headers)
	}
	var reader io.Reader
	if body != nil {
		reader = bytes.NewReader(body)
	}
	req, err := http.NewRequestWithContext(ctx, method, url, reader)
	if err != nil {
		return nil, invalidParam("request", err.Error())
	}
	req.Header = headers
	return req, nil
}

// executeResponse 执行结果（非 2xx 时 Status/Header/Body 仍返回，由调用方归一——mesh 需保留原文）。
type executeResponse struct {
	Status int
	Header http.Header
	Body   []byte
	Err    *VeloxError // 仅传输层故障（含超时）；非 2xx 不填此字段
}

// maxOf1 尝试次数下限保护（1 = 不重试）。
func maxOf1(n int) int {
	if n < 1 {
		return 1
	}
	return n
}

// execute 通用执行器：发送 + 重试 + 传输错误分类（语义规格 §2.2/§2.3）。
// 非 2xx 的可重试类别（429/5xx）在传输层消化；次数用尽或不可重试时原样返回 payload。
func (c *Client) execute(ctx context.Context, method, url string, target InjectTarget,
	operation string, explicit http.Header, body []byte, policy RetryPolicy, timeout time.Duration) executeResponse {
	attempt := 1
	for {
		resp, retryable := c.attemptOnce(ctx, method, url, target, operation, explicit, body, timeout)
		verr := resp.Err
		if verr == nil && !isSuccess(resp.Status) {
			verr = normalizeError(resp.Status, resp.Body)
		}
		if !retryable || attempt >= maxOf1(policy.MaxAttempts) {
			return resp
		}
		// 可重试：按策略退避（stop/close/ctx 取消即中断）。
		if !backoffSleep(policy.DelayMs(attempt), c.closeCh, ctx.Done()) {
			return executeResponse{Err: transportError(TransportOther, url)}
		}
		attempt++
	}
}

// attemptOnce 单次尝试；retryable 表示结果按冻结分类可重试（结果本身仍返回）。
func (c *Client) attemptOnce(ctx context.Context, method, url string, target InjectTarget,
	operation string, explicit http.Header, body []byte, timeout time.Duration) (executeResponse, bool) {
	attemptCtx := ctx
	if timeout > 0 {
		var cancel context.CancelFunc
		attemptCtx, cancel = context.WithTimeout(ctx, timeout)
		defer cancel()
	}
	req, verr := c.request(attemptCtx, method, url, target, operation, explicit, body)
	if verr != nil {
		return executeResponse{Err: verr}, false
	}
	resp, err := c.http.Do(req)
	if err != nil {
		verr := transportError(classifyTransportError(err), url)
		return executeResponse{Err: verr}, verr.IsRetryable()
	}
	respBody, readErr := io.ReadAll(resp.Body)
	_ = resp.Body.Close()
	if readErr != nil {
		verr := transportError(classifyTransportError(readErr), url)
		return executeResponse{Err: verr}, verr.IsRetryable()
	}
	if isSuccess(resp.StatusCode) {
		return executeResponse{Status: resp.StatusCode, Header: resp.Header, Body: respBody}, false
	}
	// 非 2xx：可重试类别（429/5xx）在传输层消化（语义规格 §2.2）；其余原样返回由调用方归一。
	return executeResponse{Status: resp.StatusCode, Header: resp.Header, Body: respBody},
		normalizeError(resp.StatusCode, respBody).IsRetryable()
}

// doJSON 发送并解析 JSON 响应（2xx；语义规格 §2.4）。
func (c *Client) doJSON(ctx context.Context, method, url string, target InjectTarget,
	operation string, body interface{}, policy RetryPolicy, timeout time.Duration, out interface{}) *VeloxError {
	var raw []byte
	var explicit http.Header
	if body != nil {
		enc, err := json.Marshal(body)
		if err != nil {
			return invalidParam("request_body", err.Error())
		}
		raw = enc
		// JSON 请求体必须带 content-type（真实 registry 的 axum Json 提取器按 content-type 判定）。
		explicit = http.Header{}
		explicit.Set("Content-Type", "application/json")
	}
	resp := c.execute(ctx, method, url, target, operation, explicit, raw, policy, timeout)
	if resp.Err != nil {
		return resp.Err
	}
	if !isSuccess(resp.Status) {
		return normalizeError(resp.Status, resp.Body)
	}
	dec := json.NewDecoder(bytes.NewReader(resp.Body))
	if err := dec.Decode(out); err != nil {
		return unknownResponse(resp.Status, fmt.Sprintf("invalid JSON response: %v", err))
	}
	return nil
}

// doOK 发送并断言成功（{"ok":true} 类响应，body 解析失败忽略）。
func (c *Client) doOK(ctx context.Context, method, url string, target InjectTarget,
	operation string, policy RetryPolicy) *VeloxError {
	resp := c.execute(ctx, method, url, target, operation, nil, nil, policy, 0)
	if resp.Err != nil {
		return resp.Err
	}
	if !isSuccess(resp.Status) {
		return normalizeError(resp.Status, resp.Body)
	}
	return nil
}

// Close 关停所有后台任务（心跳/watch/poll；幂等；有界等待 5s），
// 随后对仍注册中的实例做**尽力而为**兜底注销（限时 2s/实例，结果仅记 E7）。
// 规格明示：兜底不保证成功，显式 Deregister 是主 API；未注销退出由 registry TTL 剔除兜底。
// Close 后所有 API 调用返回 KindClosed 错误。
func (c *Client) Close() {
	c.closeOnce.Do(func() {
		c.closed.Store(true)
		close(c.closeCh)
		done := make(chan struct{})
		go func() {
			c.wg.Wait()
			close(done)
		}()
		select {
		case <-done:
		case <-time.After(5 * time.Second):
		}
		// 尽力而为兜底注销（E7；与 Rust Drop 兜底同口径：限时 2s、不阻塞退出、不保证成功）。
		c.liveMu.Lock()
		handles := make([]*handleCore, 0, len(c.live))
		for _, h := range c.live {
			handles = append(handles, h)
		}
		c.live = make(map[string]*handleCore)
		c.liveMu.Unlock()
		for _, h := range handles {
			if h.deregistered.Load() {
				continue
			}
			h.deregistered.Store(true)
			ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
			url := c.settings.RegistryEndpoint + "/api/v1/registry/services/" + h.service + "/instances/" + h.id
			resp := c.execute(ctx, http.MethodDelete, url, TargetRegistry, "auto_deregister",
				nil, nil, c.settings.RetryWrite, 0)
			detail := "ok"
			switch {
			case ctx.Err() != nil:
				detail = "timeout"
			case resp.Err != nil:
				detail = "failed: " + resp.Err.Error()
			case !isSuccess(resp.Status):
				detail = "failed: " + normalizeError(resp.Status, resp.Body).Error()
			}
			c.emit(EventAutoDeregisterTriggered, "service="+h.service+" id="+h.id+" result="+detail)
			cancel()
		}
	})
}

// normalizeError 状态码与 body 归一为错误（语义规格 §2.4 冻结）：
// {"code","message"} JSON → Api 透传稳定 code；否则 UnknownResponse 保留状态码。
func normalizeError(status int, body []byte) *VeloxError {
	var parsed struct {
		Code    *string `json:"code"`
		Message *string `json:"message"`
	}
	trimmed := bytes.TrimSpace(body)
	if len(trimmed) > 0 && json.Unmarshal(trimmed, &parsed) == nil && parsed.Code != nil {
		msg := ""
		if parsed.Message != nil {
			msg = *parsed.Message
		}
		return apiError(*parsed.Code, msg, status)
	}
	return unknownResponse(status, truncateDetail(string(body)))
}

func truncateDetail(s string) string {
	runes := []rune(s)
	if len(runes) > 256 {
		return string(runes[:256])
	}
	return s
}

func isSuccess(status int) bool { return status >= 200 && status < 300 }

// describe 错误单行摘要（不含凭据；日志红线）。
func describe(err *VeloxError) string {
	switch err.Kind {
	case KindApi:
		return fmt.Sprintf("api code=%s status=%d message=%s", err.Code, err.Status, err.Message)
	case KindUnknownResponse:
		return fmt.Sprintf("unknown_response status=%d detail=%s", err.Status, err.Detail)
	case KindTransport:
		return fmt.Sprintf("transport kind=%s endpoint=%s", err.Transport, err.Endpoint)
	case KindInvalidParameter:
		return fmt.Sprintf("invalid_parameter %s: %s", err.ParamName, err.Reason)
	case KindNoSnapshot:
		return fmt.Sprintf("no_snapshot endpoint=%s", err.Endpoint)
	default:
		return "closed"
	}
}
