package unit

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	velox "github.com/velox-project/velox-client-go/veloxclient"
)

// 注册生命周期（S1/S11/AC-2/AC-15 口径；mock HTTP 服务）。

type registryMock struct {
	mu       sync.Mutex
	deletes  int32
	beats    int32
	beatFail int32 // 前 N 次心跳返回 404（模拟 TTL 剔除）
	failReg  bool  // 注册返回 500
	failDel  bool  // 注销返回 500
}

func (m *registryMock) handler() http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/registry/services/demo/instances":
			if m.failReg {
				w.WriteHeader(http.StatusInternalServerError)
				_, _ = w.Write([]byte(`{"code":"persist_failed","message":"down"}`))
				return
			}
			_, _ = w.Write([]byte(`{"id":"id-1"}`))
		case r.Method == http.MethodPut && r.URL.Path == "/api/v1/registry/services/demo/instances/id-1/heartbeat":
			if n := atomic.AddInt32(&m.beats, 1); int(n) <= int(atomic.LoadInt32(&m.beatFail)) {
				w.WriteHeader(http.StatusNotFound)
				_, _ = w.Write([]byte(`{"code":"instance_not_found","message":"expired"}`))
				return
			}
			_, _ = w.Write([]byte(`{"ok":true}`))
		case r.Method == http.MethodDelete && r.URL.Path == "/api/v1/registry/services/demo/instances/id-1":
			if m.failDel {
				w.WriteHeader(http.StatusInternalServerError)
				_, _ = w.Write([]byte(`{"code":"persist_failed","message":"down"}`))
				return
			}
			atomic.AddInt32(&m.deletes, 1)
			_, _ = w.Write([]byte(`{"ok":true}`))
		default:
			w.WriteHeader(http.StatusNotFound)
			_, _ = w.Write([]byte(fmt.Sprintf(`{"code":"service_not_found","message":"unknown route %s %s"}`, r.Method, r.URL.Path)))
		}
	}
}

func newTestClient(t *testing.T, srvURL string, opts ...velox.Option) *velox.Client {
	t.Helper()
	opts = append([]velox.Option{
		velox.WithRegistryEndpoint(srvURL),
		velox.WithRetryRead(velox.RetryPolicy{MaxAttempts: 1, BaseDelayMs: 1, MaxDelayMs: 2, Jitter: false}),
	}, opts...)
	c, err := velox.NewClient(opts...)
	if err != nil {
		t.Fatalf("NewClient: %v", err)
	}
	return c
}

// TestRegisterDeregisterLifecycle：注册可见 → 注销 → 幂等注销不发请求（S1③/S11①）。
func TestRegisterDeregisterLifecycle(t *testing.T) {
	mock := &registryMock{}
	srv := httptest.NewServer(mock.handler())
	defer srv.Close()
	client := newTestClient(t, srv.URL)
	defer client.Close()

	h, err := client.Register(context.Background(), velox.NewRegisterRequest("demo", "127.0.0.1", 9100))
	if err != nil {
		t.Fatalf("Register: %v", err)
	}
	if h.ID() != "id-1" || h.Service() != "demo" {
		t.Errorf("handle = id=%q service=%q", h.ID(), h.Service())
	}
	outcome, err := client.Deregister(context.Background(), h)
	if err != nil || outcome != velox.Deregistered {
		t.Fatalf("Deregister = %v/%v", outcome, err)
	}
	if !h.IsDeregistered() {
		t.Error("IsDeregistered = false after Deregister")
	}
	outcome, err = client.Deregister(context.Background(), h)
	if err != nil || outcome != velox.AlreadyDeregistered {
		t.Fatalf("second Deregister = %v/%v, want AlreadyDeregistered", outcome, err)
	}
	if n := atomic.LoadInt32(&mock.deletes); n != 1 {
		t.Errorf("DELETE hits = %d, want 1（本地已注销直接返回，不发请求）", n)
	}
}

// TestDeregister404Idempotent：服务端 404 instance_not_found 亦映射为已注销（语义规格 §3.1①）。
func TestDeregister404Idempotent(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPost:
			_, _ = w.Write([]byte(`{"id":"id-1"}`))
		default: // DELETE
			w.WriteHeader(http.StatusNotFound)
			_, _ = w.Write([]byte(`{"code":"instance_not_found","message":"expired"}`))
		}
	}))
	defer srv.Close()
	client := newTestClient(t, srv.URL)
	defer client.Close()
	h, err := client.Register(context.Background(), velox.NewRegisterRequest("demo", "127.0.0.1", 9100))
	if err != nil {
		t.Fatalf("Register: %v", err)
	}
	outcome, err := client.Deregister(context.Background(), h)
	if err != nil || outcome != velox.AlreadyDeregistered {
		t.Fatalf("Deregister = %v/%v, want AlreadyDeregistered", outcome, err)
	}
}

// TestDeregisterFailureResetsFlag：注销失败不吞错，允许显式重试（幂等语义）。
func TestDeregisterFailureResetsFlag(t *testing.T) {
	mock := &registryMock{failDel: true}
	srv := httptest.NewServer(mock.handler())
	defer srv.Close()
	client := newTestClient(t, srv.URL)
	defer client.Close()
	h, _ := client.Register(context.Background(), velox.NewRegisterRequest("demo", "127.0.0.1", 9100))
	if _, err := client.Deregister(context.Background(), h); err == nil {
		t.Fatal("expected deregister error")
	}
	if h.IsDeregistered() {
		t.Error("flag must reset on failure to allow explicit retry")
	}
}

// TestHeartbeatTicksAndStop：内置心跳任务按设置间隔跳动；注销后停止（S1②/AC-2①②③）。
func TestHeartbeatTicksAndStop(t *testing.T) {
	mock := &registryMock{}
	srv := httptest.NewServer(mock.handler())
	defer srv.Close()
	client := newTestClient(t, srv.URL)
	defer client.Close()

	h, err := client.Register(context.Background(), velox.NewRegisterRequest("demo", "127.0.0.1", 9100))
	if err != nil {
		t.Fatalf("Register: %v", err)
	}
	ctl := h.HeartbeatControl()
	if ctl.IntervalSecs() != 10 { // 默认 ttl/3（AC-2⑤）
		t.Errorf("default interval = %d, want 10", ctl.IntervalSecs())
	}
	ctl.SetIntervalSecs(1) // 立即生效于下一轮（Q5）
	if ctl.IntervalSecs() != 1 {
		t.Errorf("interval after set = %d", ctl.IntervalSecs())
	}
	waitFor(t, 2500*time.Millisecond, func() bool { return atomic.LoadInt32(&mock.beats) >= 2 })
	// 注销后心跳停止（等待窗口内不再增长）。
	before := atomic.LoadInt32(&mock.beats)
	if _, err := client.Deregister(context.Background(), h); err != nil {
		t.Fatalf("Deregister: %v", err)
	}
	time.Sleep(1300 * time.Millisecond)
	if after := atomic.LoadInt32(&mock.beats); after != before {
		t.Errorf("beats grew after deregister: %d -> %d", before, after)
	}
}

// TestHeartbeatPauseResume：启停句柄（Q5）。
func TestHeartbeatPauseResume(t *testing.T) {
	mock := &registryMock{}
	srv := httptest.NewServer(mock.handler())
	defer srv.Close()
	client := newTestClient(t, srv.URL)
	defer client.Close()

	h, _ := client.Register(context.Background(), velox.NewRegisterRequest("demo", "127.0.0.1", 9100))
	ctl := h.HeartbeatControl()
	ctl.SetIntervalSecs(1)
	waitFor(t, 2000*time.Millisecond, func() bool { return atomic.LoadInt32(&mock.beats) >= 1 })
	ctl.Pause()
	if !ctl.IsPaused() {
		t.Fatal("IsPaused = false after Pause")
	}
	time.Sleep(1500 * time.Millisecond) // > 1 个间隔（在途的一次不受影响）
	pausedAt := atomic.LoadInt32(&mock.beats)
	if pausedAt >= 3 {
		t.Errorf("beats during pause grew too much: %d（暂停应基本停跳）", pausedAt)
	}
	ctl.Resume()
	waitFor(t, 2500*time.Millisecond, func() bool { return atomic.LoadInt32(&mock.beats) >= pausedAt+1 })
}

// TestHeartbeat404StopsTask：404 instance_not_found → 任务停止 + E3 终态（语义规格 §3.1③）。
func TestHeartbeat404StopsTask(t *testing.T) {
	mock := &registryMock{beatFail: 1}
	srv := httptest.NewServer(mock.handler())
	defer srv.Close()
	logger := &recordingLogger{}
	client := newTestClient(t, srv.URL)
	client.SetLogger(logger)
	defer client.Close()

	h, err := client.Register(context.Background(), velox.NewRegisterRequest("demo", "127.0.0.1", 9100))
	if err != nil {
		t.Fatalf("Register: %v", err)
	}
	h.HeartbeatControl().SetIntervalSecs(1) // 加速首跳（默认 ttl/3=10s 会超出用例窗口）
	waitFor(t, 2500*time.Millisecond, func() bool {
		return logger.has("E3_heartbeat_failed_backoff terminal")
	})
	if !logger.has("E3_heartbeat_failed_backoff terminal") {
		t.Fatalf("E3 terminal event missing, events=%v", logger.events)
	}
	// 任务停止后心跳计数稳定（无重试、无后续跳动）。
	time.Sleep(1200 * time.Millisecond)
	if beats := atomic.LoadInt32(&mock.beats); beats != 1 {
		t.Errorf("beats = %d, want 1（404 终态后任务停止）", beats)
	}
}

// TestHeartbeatBackoffCapAndRecovery：连续失败快速重试（间隔 ≤ 正常间隔），恢复发 E6（S2/AC-2④⑤）。
func TestHeartbeatBackoffCapAndRecovery(t *testing.T) {
	mock := &heartbeatFailMock{failUntil: 2}
	srv := httptest.NewServer(mock.handler())
	defer srv.Close()
	logger := &recordingLogger{}
	client := newTestClient(t, srv.URL)
	client.SetLogger(logger)
	defer client.Close()

	h, err := client.Register(context.Background(), velox.NewRegisterRequest("demo", "127.0.0.1", 9100))
	if err != nil {
		t.Fatalf("Register: %v", err)
	}
	h.HeartbeatControl().SetIntervalSecs(1) // 加速首跳与快速重试节奏
	waitFor(t, 4000*time.Millisecond, func() bool { return logger.has(velox.EventResumedRenewal.String()) })
	if !logger.has(velox.EventResumedRenewal.String()) {
		t.Fatalf("E6 missing, events=%v", logger.events)
	}
	if !logger.has(velox.EventHeartbeatFailedBackoff.String()) {
		t.Fatalf("E3 missing, events=%v", logger.events)
	}
}

// TestCloseAutoDeregister：Close 兜底注销仍注册实例并发 E7（Go 无 GC 终结器的 Drop 等价口径）。
func TestCloseAutoDeregister(t *testing.T) {
	mock := &registryMock{}
	srv := httptest.NewServer(mock.handler())
	defer srv.Close()
	logger := &recordingLogger{}
	client := newTestClient(t, srv.URL)
	client.SetLogger(logger)

	if _, err := client.Register(context.Background(), velox.NewRegisterRequest("demo", "127.0.0.1", 9100)); err != nil {
		t.Fatalf("Register: %v", err)
	}
	client.Close()
	if n := atomic.LoadInt32(&mock.deletes); n != 1 {
		t.Errorf("auto deregister DELETE hits = %d, want 1", n)
	}
	if !logger.has(velox.EventAutoDeregisterTriggered.String()) {
		t.Errorf("E7 missing, events=%v", logger.events)
	}
}

// TestRepeatedRegisterCreatesNewInstance：重复 register = 新实例（S11②；文档明示业务应避免）。
func TestRepeatedRegisterCreatesNewInstance(t *testing.T) {
	var mu sync.Mutex
	next := 0
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		next++
		id := fmt.Sprintf("id-%d", next)
		mu.Unlock()
		_, _ = w.Write([]byte(`{"id":"` + id + `"}`))
	}))
	defer srv.Close()
	client := newTestClient(t, srv.URL)
	defer client.Close()
	ctx := context.Background()
	h1, err := client.Register(ctx, velox.NewRegisterRequest("demo", "127.0.0.1", 9100))
	if err != nil {
		t.Fatalf("Register#1: %v", err)
	}
	h2, err := client.Register(ctx, velox.NewRegisterRequest("demo", "127.0.0.1", 9100))
	if err != nil {
		t.Fatalf("Register#2: %v", err)
	}
	if h1.ID() == h2.ID() {
		t.Errorf("repeated register must create new instance, got same id %q", h1.ID())
	}
}

// waitFor 轮询等待条件成立（测试辅助）。
func waitFor(t *testing.T, within time.Duration, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(within)
	for time.Now().Before(deadline) {
		if cond() {
			return
		}
		time.Sleep(20 * time.Millisecond)
	}
}

// heartbeatFailMock：心跳端点前 N 次返回 500，其余成功（快速重试与恢复口径）。
type heartbeatFailMock struct {
	failUntil int32
	beats     int32
}

func (m *heartbeatFailMock) handler() http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPost:
			_, _ = w.Write([]byte(`{"id":"id-1"}`))
		case r.Method == http.MethodPut:
			if atomic.AddInt32(&m.beats, 1) <= atomic.LoadInt32(&m.failUntil) {
				w.WriteHeader(http.StatusInternalServerError)
				_, _ = w.Write([]byte(`{"code":"persist_failed","message":"down"}`))
				return
			}
			_, _ = w.Write([]byte(`{"ok":true}`))
		default:
			w.WriteHeader(http.StatusNotFound)
			_, _ = w.Write([]byte(`{"code":"service_not_found","message":"x"}`))
		}
	}
}
