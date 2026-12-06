package unit

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	velox "github.com/velox-project/velox-client-go/veloxclient"
)

// watch 四分支（S5/AC-4/TC-09 口径）与配置读取/轮询（S6/AC-5 口径）；mock HTTP 服务。

// TestClampWatchTimeout：timeout_secs >300 钳制 300 后发出（原值不发服务端，TC-09④）。
func TestClampWatchTimeout(t *testing.T) {
	cases := []struct{ in, want uint64 }{
		{0, 1}, {1, 1}, {30, 30}, {299, 299}, {300, 300}, {301, 300}, {10 << 10, 300},
	}
	for _, tc := range cases {
		if got := velox.ClampWatchTimeout(tc.in); got != tc.want {
			t.Errorf("ClampWatchTimeout(%d) = %d, want %d", tc.in, got, tc.want)
		}
	}
}

// TestShouldNotify：index 变化才回调；首轮回调（语义规格 §4③）。
func TestShouldNotify(t *testing.T) {
	if !velox.ShouldNotify(false, 0, 7) {
		t.Error("first notification must fire")
	}
	if velox.ShouldNotify(true, 7, 7) {
		t.Error("same index (empty spin) must not fire")
	}
	if !velox.ShouldNotify(true, 7, 8) {
		t.Error("index change must fire")
	}
}

// watchStep 场景脚本单步：fail=true 返回 500；否则返回 index。
type watchStep struct {
	fail  bool
	index uint64
}

type watchMock struct {
	mu       sync.Mutex
	requests []string // 收到的 query（index/timeout_secs）记录
	script   []watchStep
	spin     uint64 // 脚本耗尽后固定返回的 index（空转 200）
}

func (m *watchMock) handler() http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		// 模拟长轮询挂起节奏（真实服务端会挂起到 timeout/变更；mock 以短挂起近似，
		// 避免「立即返回空转」造成客户端热循环——客户端语义本身按规格实现）。
		time.Sleep(120 * time.Millisecond)
		m.mu.Lock()
		n := len(m.requests)
		m.requests = append(m.requests, "index="+r.URL.Query().Get("index")+"&timeout_secs="+r.URL.Query().Get("timeout_secs"))
		var step watchStep
		if n < len(m.script) {
			step = m.script[n]
		} else {
			step = watchStep{index: m.spin}
		}
		m.mu.Unlock()
		if step.fail {
			w.WriteHeader(http.StatusInternalServerError)
			_, _ = w.Write([]byte(`{"code":"persist_failed","message":"down"}`))
			return
		}
		services := map[string]interface{}{
			"svc": []map[string]interface{}{{
				"id": "i1", "service": "svc", "address": "127.0.0.1", "port": 9001,
				"metadata": map[string]string{}, "seconds_since_heartbeat": 1, "healthy": true,
			}},
		}
		body, _ := json.Marshal(map[string]interface{}{"index": step.index, "services": services})
		_, _ = w.Write(body)
	}
}

// TestWatchSessionFlow：首轮立即快照回调 → index 纠正 → 空转不回调（S5①③）。
func TestWatchSessionFlow(t *testing.T) {
	mock := &watchMock{script: []watchStep{{index: 1}, {index: 2}}, spin: 2}
	srv := httptest.NewServer(mock.handler())
	defer srv.Close()
	logger := &recordingLogger{}
	client := newTestClient(t, srv.URL, velox.WithWatchTimeoutSecs(1))
	client.SetLogger(logger)
	defer client.Close()

	var mu sync.Mutex
	var got []uint64
	client.Watch(context.Background(), velox.WatchCallbackFunc(func(e *velox.ChangeEvent) {
		mu.Lock()
		got = append(got, e.Index)
		mu.Unlock()
	}))
	// 期望回调序列：index=1（首轮）、index=2（变更）、之后空转 index=2 不再回调。
	waitFor(t, 2500*time.Millisecond, func() bool {
		mu.Lock()
		defer mu.Unlock()
		return len(got) >= 2
	})
	time.Sleep(700 * time.Millisecond) // 空转窗口
	mu.Lock()
	defer mu.Unlock()
	if len(got) != 2 || got[0] != 1 || got[1] != 2 {
		t.Fatalf("callbacks = %v, want [1 2]（空转不回调）", got)
	}
	mock.mu.Lock()
	defer mock.mu.Unlock()
	if len(mock.requests) < 3 {
		t.Fatalf("requests = %v", mock.requests)
	}
	if mock.requests[0] != "index=&timeout_secs=1" {
		t.Errorf("first request = %q, want 无 index 且 timeout 钳制后原样", mock.requests[0])
	}
	if mock.requests[1] != "index=1&timeout_secs=1" {
		t.Errorf("second request = %q, want 游标纠正为 1", mock.requests[1])
	}
	if mock.requests[2] != "index=2&timeout_secs=1" {
		t.Errorf("third request = %q, want 游标纠正为 2", mock.requests[2])
	}
	if logger.has(velox.EventWatchReconnect.String()) {
		t.Errorf("unexpected E8 in happy path: %v", logger.events)
	}
}

// TestWatchReconnectFromCursor：断线按退避重建 + 从最后已知 index 恢复（S5④/E8）。
func TestWatchReconnectFromCursor(t *testing.T) {
	mock := &watchMock{script: []watchStep{{index: 1}, {fail: true}, {index: 2}}, spin: 2}
	srv := httptest.NewServer(mock.handler())
	defer srv.Close()
	logger := &recordingLogger{}
	client := newTestClient(t, srv.URL, velox.WithWatchTimeoutSecs(1))
	client.SetLogger(logger)
	defer client.Close()

	var mu sync.Mutex
	var got []uint64
	client.Watch(context.Background(), velox.WatchCallbackFunc(func(e *velox.ChangeEvent) {
		mu.Lock()
		got = append(got, e.Index)
		mu.Unlock()
	}))
	waitFor(t, 3000*time.Millisecond, func() bool {
		mu.Lock()
		defer mu.Unlock()
		return len(got) >= 2
	})
	if !logger.has(velox.EventWatchReconnect.String()) {
		t.Fatalf("E8 missing, events=%v", logger.events)
	}
	mu.Lock()
	defer mu.Unlock()
	if got[0] != 1 || got[1] != 2 {
		t.Errorf("callbacks = %v, want [1 2]", got)
	}
	// 失败恢复后从最后已知 index 续传（第 3 次请求 index=1 → 服务端返回 2）。
	mock.mu.Lock()
	defer mock.mu.Unlock()
	if len(mock.requests) < 3 || mock.requests[2] != "index=1&timeout_secs=1" {
		t.Errorf("post-recovery request = %v, want index=1 preserved", mock.requests)
	}
}

// TestWatchStop：stop() 优雅退出长轮询任务。
func TestWatchStop(t *testing.T) {
	mock := &watchMock{script: []watchStep{{index: 1}}, spin: 1}
	srv := httptest.NewServer(mock.handler())
	defer srv.Close()
	client := newTestClient(t, srv.URL, velox.WithWatchTimeoutSecs(1))
	defer client.Close()
	h := client.Watch(context.Background(), velox.WatchCallbackFunc(func(*velox.ChangeEvent) {}))
	waitFor(t, 1500*time.Millisecond, func() bool {
		mock.mu.Lock()
		defer mock.mu.Unlock()
		return len(mock.requests) >= 1
	})
	h.Stop()
	h.Stop()                           // 幂等
	time.Sleep(400 * time.Millisecond) // 在途的一次请求收尾（不受 stop 影响，下一轮起生效）
	mock.mu.Lock()
	n := len(mock.requests)
	mock.mu.Unlock()
	time.Sleep(600 * time.Millisecond) // 远超一个挂起周期：不应再有新请求
	mock.mu.Lock()
	defer mock.mu.Unlock()
	if len(mock.requests) != n {
		t.Errorf("requests grew after stop settle: %d -> %d", n, len(mock.requests))
	}
}

// TestGetConfigAndKey：ns 整读 + 单键一致；JSON 值原样保真（S6①/TC-11）。
func TestGetConfigAndKey(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/api/v1/config/app":
			_, _ = w.Write([]byte(`{"str":"hello","num":42,"obj":{"a":1},"arr":[1,2],"bool":true}`))
		case "/api/v1/config/app/num":
			_, _ = w.Write([]byte(`42`))
		default:
			w.WriteHeader(http.StatusNotFound)
			_, _ = w.Write([]byte(`{"code":"config_not_found","message":"missing"}`))
		}
	}))
	defer srv.Close()
	client := newTestClient(t, srv.URL, velox.WithConfigEndpoint(srv.URL))
	defer client.Close()
	ctx := context.Background()
	vals, err := client.GetConfig(ctx, "app")
	if err != nil {
		t.Fatalf("GetConfig: %v", err)
	}
	if string(vals["str"]) != `"hello"` || string(vals["num"]) != "42" {
		t.Errorf("values = %v（须原样保真）", vals)
	}
	key, err := client.GetConfigKey(ctx, "app", "num")
	if err != nil || string(key) != "42" {
		t.Fatalf("GetConfigKey = %s/%v", key, err)
	}
	_, err = client.GetConfig(ctx, "nope")
	ve, ok := err.(*velox.VeloxError)
	if !ok || ve.Code != "config_not_found" {
		t.Fatalf("err = %v, want config_not_found 透传（TC-14①）", err)
	}
	if _, err := client.GetConfig(ctx, ""); err == nil {
		t.Error("empty namespace must be rejected")
	}
	if _, err := client.GetConfigKey(ctx, "app", " "); err == nil {
		t.Error("blank key must be rejected")
	}
}

// TestConfigPoll：首次立即回调 + 值变化才回调 + stop 退出（S6②/TC-13）。
func TestConfigPoll(t *testing.T) {
	var mu sync.Mutex
	version := 0
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		v := version
		mu.Unlock()
		_, _ = w.Write([]byte(fmt.Sprintf(`{"v":%d}`, v)))
	}))
	defer srv.Close()
	client := newTestClient(t, srv.URL, velox.WithConfigEndpoint(srv.URL))
	defer client.Close()

	var pollMu sync.Mutex
	var values []int
	h, err := client.ConfigPoll(context.Background(), "app", 50,
		velox.ConfigPollCallbackFunc(func(ns string, vals velox.NamespaceValues) {
			var v int
			_ = json.Unmarshal(vals["v"], &v) // JSON 标量值原样
			pollMu.Lock()
			values = append(values, v)
			pollMu.Unlock()
		}))
	if err != nil {
		t.Fatalf("ConfigPoll: %v", err)
	}
	waitFor(t, 1500*time.Millisecond, func() bool {
		pollMu.Lock()
		defer pollMu.Unlock()
		return len(values) >= 1
	})
	mu.Lock()
	version = 1 // 值变化 → 下一轮触发回调
	mu.Unlock()
	waitFor(t, 1500*time.Millisecond, func() bool {
		pollMu.Lock()
		defer pollMu.Unlock()
		return len(values) >= 2 && values[len(values)-1] == 1
	})
	time.Sleep(200 * time.Millisecond)
	pollMu.Lock()
	defer pollMu.Unlock()
	last := values[len(values)-1]
	countSame := 0
	for _, v := range values {
		if v == last {
			countSame++
		}
	}
	if countSame != 1 {
		t.Errorf("same value notified %d times, want 1（值不变不回调）", countSame)
	}
	h.Stop()
	h.Stop() // 幂等
}

// TestValidatePollIntervalMs：间隔 ≤0 构造期拒绝（TC-14②）。
func TestValidatePollIntervalMs(t *testing.T) {
	if err := velox.ValidatePollIntervalMs(0); err == nil {
		t.Error("interval 0 must be rejected")
	}
	if err := velox.ValidatePollIntervalMs(1); err != nil {
		t.Errorf("interval 1 must pass: %v", err)
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {}))
	defer srv.Close()
	client := newTestClient(t, srv.URL)
	defer client.Close()
	if _, err := client.ConfigPoll(context.Background(), "app", 0,
		velox.ConfigPollCallbackFunc(func(string, velox.NamespaceValues) {})); err == nil {
		t.Error("ConfigPoll interval 0 must be rejected at construction")
	}
}

// TestMeshURL：URL 拼装（纯函数；S7②）。
func TestMeshURL(t *testing.T) {
	cases := []struct{ endpoint, service, path, want string }{
		{"http://127.0.0.1:8100", "svc", "", "http://127.0.0.1:8100/proxy/svc"},
		{"http://127.0.0.1:8100/", "svc", "", "http://127.0.0.1:8100/proxy/svc"},
		{"http://127.0.0.1:8100", "svc", "greeting", "http://127.0.0.1:8100/proxy/svc/greeting"},
		{"http://127.0.0.1:8100", "svc", "/greeting", "http://127.0.0.1:8100/proxy/svc/greeting"},
		{"http://127.0.0.1:8100", "svc", "echo/deep", "http://127.0.0.1:8100/proxy/svc/echo/deep"},
	}
	for _, tc := range cases {
		if got := velox.MeshURL(tc.endpoint, tc.service, tc.path); got != tc.want {
			t.Errorf("MeshURL(%q,%q,%q) = %q, want %q", tc.endpoint, tc.service, tc.path, got, tc.want)
		}
	}
}

// TestMeshInvoke：2xx 透传 / velox 契约错误 / 非契约 UnknownResponse / 默认不重试（S7/AC-6）。
func TestMeshInvoke(t *testing.T) {
	var hits int32
	meshSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/proxy/greeting":
			_, _ = w.Write([]byte(`{"msg":"hi"}`))
		case "/proxy/veloxerr":
			w.WriteHeader(http.StatusBadGateway)
			_, _ = w.Write([]byte(`{"code":"service_not_found","message":"no healthy instance"}`))
		case "/proxy/raw":
			w.WriteHeader(http.StatusServiceUnavailable)
			_, _ = w.Write([]byte(`upstream html crash`))
		case "/proxy/counted":
			atomic.AddInt32(&hits, 1)
			w.WriteHeader(http.StatusInternalServerError)
			_, _ = w.Write([]byte(`{"code":"storage_internal_error","message":"down"}`))
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer meshSrv.Close()
	client, _ := velox.NewClient(velox.WithMeshEndpoint(meshSrv.URL))
	defer client.Close()
	ctx := context.Background()

	resp, err := client.Invoke(ctx, velox.NewMeshGet("greeting", ""))
	if err != nil || resp.Status != 200 || resp.Text() != `{"msg":"hi"}` {
		t.Fatalf("2xx invoke = %v/%v", resp, err)
	}
	var out struct {
		Msg string `json:"msg"`
	}
	if err := resp.JSON(&out); err != nil || out.Msg != "hi" {
		t.Errorf("JSON() = %v/%v", out, err)
	}

	_, err = client.Invoke(ctx, velox.NewMeshGet("veloxerr", ""))
	ve, ok := err.(*velox.VeloxError)
	if !ok || ve.Kind != velox.KindApi || ve.Code != "service_not_found" || ve.Status != 502 {
		t.Errorf("velox contract error = %v, want Api service_not_found status=502", err)
	}

	_, err = client.Invoke(ctx, velox.NewMeshGet("raw", ""))
	ve, ok = err.(*velox.VeloxError)
	if !ok || ve.Kind != velox.KindUnknownResponse || ve.Status != 503 {
		t.Errorf("unknown response = %v, want UnknownResponse status=503", err)
	}

	// mesh 默认 max_attempts=1（代理调用不自动重试）。
	_, _ = client.Invoke(ctx, velox.NewMeshGet("counted", ""))
	if n := atomic.LoadInt32(&hits); n != 1 {
		t.Errorf("mesh hits = %d, want 1（默认不重试）", n)
	}

	if _, err := client.Invoke(ctx, velox.NewMeshGet("", "")); err == nil {
		t.Error("empty service must be rejected")
	}
}

// TestMeshRetryConfigurable：mesh 策略可调大（设置表「构造参数可调大」）。
func TestMeshRetryConfigurable(t *testing.T) {
	var hits int32
	meshSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if atomic.AddInt32(&hits, 1) <= 2 {
			w.WriteHeader(http.StatusInternalServerError)
			_, _ = w.Write([]byte(`{"code":"storage_internal_error","message":"down"}`))
			return
		}
		_, _ = w.Write([]byte(`ok`))
	}))
	defer meshSrv.Close()
	client, _ := velox.NewClient(
		velox.WithMeshEndpoint(meshSrv.URL),
		velox.WithRetryMesh(velox.RetryPolicy{MaxAttempts: 3, BaseDelayMs: 1, MaxDelayMs: 2, Jitter: false}),
	)
	defer client.Close()
	resp, err := client.Invoke(context.Background(), velox.NewMeshGet("counted", ""))
	if err != nil || resp.Status != 200 {
		t.Fatalf("invoke = %v/%v", resp, err)
	}
	if n := atomic.LoadInt32(&hits); n != 3 {
		t.Errorf("hits = %d, want 3", n)
	}
}

// TestDefaultHeaders：默认 header 按序生效于全部出站请求。
func TestDefaultHeaders(t *testing.T) {
	var seen int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("x-tenant") == "acme" {
			atomic.AddInt32(&seen, 1)
		}
		_, _ = w.Write([]byte(`[]`))
	}))
	defer srv.Close()
	client, _ := velox.NewClient(
		velox.WithRegistryEndpoint(srv.URL),
		velox.WithDefaultHeader("x-tenant", "acme"),
	)
	defer client.Close()
	if _, err := client.ListServices(context.Background()); err != nil {
		t.Fatalf("ListServices: %v", err)
	}
	if atomic.LoadInt32(&seen) != 1 {
		t.Errorf("default header seen = %d, want 1", seen)
	}
}

// TestInvalidParamResponses：服务端 400 invalid_parameter 透传稳定 code（S8①）。
func TestInvalidParamResponses(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusBadRequest)
		_, _ = w.Write([]byte(`{"code":"invalid_parameter","message":"service name required"}`))
	}))
	defer srv.Close()
	client := newTestClient(t, srv.URL)
	defer client.Close()
	_, err := client.ListServices(context.Background())
	ve, ok := err.(*velox.VeloxError)
	if !ok || ve.Code != "invalid_parameter" || ve.Status != 400 {
		t.Fatalf("err = %v, want Api invalid_parameter status=400", err)
	}
}
