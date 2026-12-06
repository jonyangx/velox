package veloxclient

import (
	"context"
	"encoding/json"
	"net/http"
	"net/url"
	"strconv"
	"sync"
	"time"
)

// ChangeEvent watch 变更事件（响应内 index + 全量服务快照）。
type ChangeEvent struct {
	// Index 服务端全局版本号。
	Index uint64
	// Services 服务名 → 实例列表。
	Services map[string][]InstanceView
}

// WatchCallback watch 回调（消费主形态；index 变化才触发）。
type WatchCallback interface {
	OnChange(event *ChangeEvent)
}

// WatchCallbackFunc 函数适配器。
type WatchCallbackFunc func(event *ChangeEvent)

// OnChange 实现 WatchCallback。
func (f WatchCallbackFunc) OnChange(event *ChangeEvent) { f(event) }

// ClampWatchTimeout 纯函数：watch timeout 钳制（>300 → 300；<1 → 1；语义规格 §4 冻结）。
func ClampWatchTimeout(requestedSecs uint64) uint64 {
	if requestedSecs < 1 {
		return 1
	}
	if requestedSecs > 300 {
		return 300
	}
	return requestedSecs
}

// ShouldNotify 纯函数：是否回调（index 变化才回调；首轮 hasNotified=false → 回调）。
func ShouldNotify(hasNotified bool, lastNotified, respIndex uint64) bool {
	return !hasNotified || lastNotified != respIndex
}

// watchHandle watch 会话（单长轮询 goroutine）。
type watchHandle struct {
	stopCh   chan struct{}
	stopOnce sync.Once
	events   chan ChangeEvent
}

// Stop 优雅退出长轮询任务（幂等）。
func (w *watchHandle) Stop() {
	w.stopOnce.Do(func() { close(w.stopCh) })
}

// Events 订阅变更流（消费形态 B，Go 惯用；缓冲 16，慢消费者丢弃不阻塞回调）。
func (w *watchHandle) Events() <-chan ChangeEvent { return w.events }

// Watch 新建 watch 会话（单长轮询 goroutine；四分支状态机，语义规格 §4）。
//
// 状态机：首轮 index 缺省立即快照 → 循环带 index 长轮询（timeout_secs 钳制 ≤300 后发出）→
// 响应内 index 纠正本地游标 → 空转不回调、index 变化才回调 →
// 失败按读退避重建（E8）并从最后 index 恢复 → Stop()/Close() 退出。
func (c *Client) Watch(ctx context.Context, cb WatchCallback) *watchHandle {
	h := &watchHandle{
		stopCh: make(chan struct{}),
		events: make(chan ChangeEvent, 16),
	}
	c.wg.Add(1)
	go c.watchLoop(ctx, cb, h)
	return h
}

func (c *Client) watchLoop(ctx context.Context, cb WatchCallback, h *watchHandle) {
	defer c.wg.Done()
	timeoutSecs := ClampWatchTimeout(c.settings.WatchTimeoutSecs)
	httpTimeout := time.Duration(c.settings.WatchHTTPTimeoutMs()) * time.Millisecond
	var cursor, lastNotified uint64
	var hasCursor, hasNotified bool
	attempt := 0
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
		watchURL := c.settings.RegistryEndpoint + "/api/v1/registry/watch"
		params := url.Values{}
		if hasCursor {
			params.Set("index", strconv.FormatUint(cursor, 10))
		}
		params.Set("timeout_secs", strconv.FormatUint(timeoutSecs, 10))
		watchURL += "?" + params.Encode()

		// 单次请求独立超时（watch_timeout + margin，长轮询挂起不被客户端超时截断）；
		// stop/close/ctx 取消经请求 ctx 传播。
		reqCtx, cancel := context.WithCancel(ctx)
		stopped := make(chan struct{})
		go func() {
			select {
			case <-h.stopCh:
				cancel()
			case <-c.closeCh:
				cancel()
			case <-stopped:
			}
		}()
		// 传输层按读策略消化可重试错误（429/5xx/瞬态），与 Rust 参考实现一致。
		resp := c.execute(reqCtx, http.MethodGet, watchURL, TargetRegistry, "watch", nil, nil,
			c.settings.RetryRead, httpTimeout)
		cancel()
		close(stopped)

		if resp.Err == nil && isSuccess(resp.Status) {
			attempt = 0
			var parsed WatchResponse
			if err := json.Unmarshal(resp.Body, &parsed); err != nil {
				// 响应非合法 JSON：按读退避重建（与传输失败同路径，E8）。
				c.emit(EventWatchReconnect, "attempt="+strconv.Itoa(attempt+1)+" error=invalid JSON response")
				if !c.watchBackoff(h, ctx, attempt+1) {
					return
				}
				attempt++
				continue
			}
			// 以响应内 index 纠正本地游标（无窗口丢失）。
			cursor = parsed.Index
			hasCursor = true
			if ShouldNotify(hasNotified, lastNotified, parsed.Index) {
				hasNotified = true
				lastNotified = parsed.Index
				event := &ChangeEvent{Index: parsed.Index, Services: parsed.Services}
				cb.OnChange(event)
				select {
				case h.events <- *event:
				default: // 慢消费者丢弃，不阻塞回调
				}
			}
			// 空转 200：不回调，回到下一轮。
			continue
		}
		attempt++
		verr := resp.Err
		if verr == nil {
			verr = normalizeError(resp.Status, resp.Body)
		}
		c.emit(EventWatchReconnect, "attempt="+strconv.Itoa(attempt)+" cursor="+boolText(hasCursor)+
			" error="+describe(verr))
		if !c.watchBackoff(h, ctx, attempt) {
			return
		}
	}
}

// watchBackoff 退避等待（stop/close/ctx 取消即中断；返回是否继续会话）。
func (c *Client) watchBackoff(h *watchHandle, ctx context.Context, attempt int) bool {
	select {
	case <-h.stopCh:
		return false
	case <-c.closeCh:
		return false
	case <-ctx.Done():
		return false
	case <-time.After(time.Duration(c.settings.RetryRead.DelayMs(attempt)) * time.Millisecond):
		return true
	}
}
