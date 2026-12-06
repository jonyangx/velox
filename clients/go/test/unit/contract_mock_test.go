package unit

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"

	velox "github.com/velox-project/velox-client-go/veloxclient"
)

// 错误归一与重试行为（S8/AC-7/AC-5② 口径；mock HTTP 服务，零网络依赖）。

type recordingLogger struct {
	events []string
}

func (l *recordingLogger) Event(event velox.ClientEvent, detail string) {
	l.events = append(l.events, event.String()+" "+detail)
}

func (l *recordingLogger) has(prefix string) bool {
	for _, e := range l.events {
		if len(e) >= len(prefix) && e[:len(prefix)] == prefix {
			return true
		}
	}
	return false
}

// TestNormalizeErrorVeloxContract：稳定 code 透传可分支（S8①）。
func TestNormalizeErrorVeloxContract(t *testing.T) {
	cases := []struct {
		status int
		body   string
		code   string
	}{
		{400, `{"code":"invalid_parameter","message":"bad request"}`, "invalid_parameter"},
		{404, `{"code":"instance_not_found","message":"no such instance"}`, "instance_not_found"},
		{404, `{"code":"service_not_found","message":"no such service"}`, "service_not_found"},
		{404, `{"code":"config_not_found","message":"missing"}`, "config_not_found"},
		{429, `{"code":"too_many_requests","message":"limited"}`, "too_many_requests"},
		{500, `{"code":"persist_failed","message":"disk"}`, "persist_failed"},
	}
	for _, tc := range cases {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(tc.status)
			_, _ = w.Write([]byte(tc.body))
		}))
		client, err := velox.NewClient(velox.WithRegistryEndpoint(srv.URL))
		if err != nil {
			t.Fatalf("NewClient: %v", err)
		}
		_, cerr := client.ListServices(context.Background())
		ve, ok := cerr.(*velox.VeloxError)
		if !ok || ve.Kind != velox.KindApi || ve.Code != tc.code || ve.Status != tc.status {
			t.Errorf("status %d: err = %v, want Api code=%s", tc.status, cerr, tc.code)
		}
		srv.Close()
		client.Close()
	}
}

// TestNormalizeErrorUnknown：非 JSON / 缺 code → UnknownResponse 保留状态码（S8②/AC-7②③）。
func TestNormalizeErrorUnknownResponse(t *testing.T) {
	cases := []struct {
		name, body string
	}{
		{"non_json", "<html>oops</html>"},
		{"missing_code", `{"message":"no code field"}`},
		{"json_scalar", `42`},
	}
	for _, tc := range cases {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.WriteHeader(http.StatusBadGateway)
			_, _ = w.Write([]byte(tc.body))
		}))
		client, _ := velox.NewClient(velox.WithRegistryEndpoint(srv.URL))
		_, err := client.ListServices(context.Background())
		ve, ok := err.(*velox.VeloxError)
		if !ok || ve.Kind != velox.KindUnknownResponse || ve.Status != http.StatusBadGateway {
			t.Errorf("%s: err = %v, want UnknownResponse status=502", tc.name, err)
		}
		srv.Close()
		client.Close()
	}
}

// TestRetry429ThenSuccess：429 归可重试退避消化，不抛业务（S6/AC-5②）。
func TestRetry429ThenSuccess(t *testing.T) {
	var hits int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		n := atomic.AddInt32(&hits, 1)
		if n <= 2 {
			w.WriteHeader(http.StatusTooManyRequests)
			_, _ = w.Write([]byte(`{"code":"too_many_requests","message":"limited"}`))
			return
		}
		_, _ = w.Write([]byte(`{"greeting":"hi"}`))
	}))
	defer srv.Close()
	client, _ := velox.NewClient(
		velox.WithConfigEndpoint(srv.URL),
		velox.WithRetryRead(velox.RetryPolicy{MaxAttempts: 5, BaseDelayMs: 1, MaxDelayMs: 2, Jitter: false}),
	)
	defer client.Close()
	vals, err := client.GetConfig(context.Background(), "app")
	if err != nil {
		t.Fatalf("GetConfig: %v", err)
	}
	if _, ok := vals["greeting"]; !ok {
		t.Fatalf("missing key: %v", vals)
	}
	if n := atomic.LoadInt32(&hits); n != 3 {
		t.Errorf("hits = %d, want 3（两次 429 退避后第三次成功）", n)
	}
}

// TestRetryExhausted：默认 5 次后返回最后一个错误，不无限重试（语义规格 §5.1）。
func TestRetryExhausted(t *testing.T) {
	var hits int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		atomic.AddInt32(&hits, 1)
		w.WriteHeader(http.StatusServiceUnavailable)
		_, _ = w.Write([]byte(`{"code":"storage_internal_error","message":"down"}`))
	}))
	defer srv.Close()
	client, _ := velox.NewClient(
		velox.WithRegistryEndpoint(srv.URL),
		velox.WithRetryRead(velox.RetryPolicy{MaxAttempts: 5, BaseDelayMs: 1, MaxDelayMs: 2, Jitter: false}),
	)
	defer client.Close()
	_, err := client.ListServices(context.Background())
	ve, ok := err.(*velox.VeloxError)
	if !ok || ve.Code != "storage_internal_error" {
		t.Fatalf("err = %v, want Api storage_internal_error", err)
	}
	if n := atomic.LoadInt32(&hits); n != 5 {
		t.Errorf("hits = %d, want 5（读默认 max_attempts）", n)
	}
}

// TestNoRetryOnBusiness4xx：业务性 4xx 不重试，立即返回业务（语义规格 §2.2）。
func TestNoRetryOnBusiness4xx(t *testing.T) {
	var hits int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		atomic.AddInt32(&hits, 1)
		w.WriteHeader(http.StatusNotFound)
		_, _ = w.Write([]byte(`{"code":"config_not_found","message":"missing"}`))
	}))
	defer srv.Close()
	client, _ := velox.NewClient(
		velox.WithConfigEndpoint(srv.URL),
		velox.WithRetryRead(velox.RetryPolicy{MaxAttempts: 5, BaseDelayMs: 1, MaxDelayMs: 2, Jitter: false}),
	)
	defer client.Close()
	_, err := client.GetConfig(context.Background(), "nope")
	ve, ok := err.(*velox.VeloxError)
	if !ok || ve.Code != "config_not_found" {
		t.Fatalf("err = %v, want Api config_not_found", err)
	}
	if n := atomic.LoadInt32(&hits); n != 1 {
		t.Errorf("hits = %d, want 1（不可重试类别立即返回）", n)
	}
}

// TestWriteFailFast：写操作默认 max_attempts=1，立即明确错误（S10③/E2/E5）。
func TestWriteFailFast(t *testing.T) {
	var hits int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		atomic.AddInt32(&hits, 1)
		w.WriteHeader(http.StatusInternalServerError)
		_, _ = w.Write([]byte(`{"code":"persist_failed","message":"down"}`))
	}))
	defer srv.Close()
	logger := &recordingLogger{}
	client, _ := velox.NewClient(velox.WithRegistryEndpoint(srv.URL))
	client.SetLogger(logger)
	defer client.Close()
	req := velox.NewRegisterRequest("demo", "127.0.0.1", 9100)
	_, err := client.Register(context.Background(), req)
	ve, ok := err.(*velox.VeloxError)
	if !ok || ve.Code != "persist_failed" {
		t.Fatalf("err = %v, want Api persist_failed", err)
	}
	if n := atomic.LoadInt32(&hits); n != 1 {
		t.Errorf("hits = %d, want 1（写默认不重试）", n)
	}
	if !logger.has(velox.EventRegisterFailed.String()) || !logger.has(velox.EventWriteFailFast.String()) {
		t.Errorf("events = %v, want E2 + E5", logger.events)
	}
}

// TestClosedClient：close 后 API 调用返回 KindClosed（语义规格 §3.1⑥）。
func TestClosedClient(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = w.Write([]byte(`[]`))
	}))
	defer srv.Close()
	client, _ := velox.NewClient(velox.WithRegistryEndpoint(srv.URL))
	client.Close()
	client.Close() // 幂等
	_, err := client.ListServices(context.Background())
	ve, ok := err.(*velox.VeloxError)
	if !ok || ve.Kind != velox.KindClosed {
		t.Fatalf("err = %v, want KindClosed", err)
	}
}

// TestRequestBodyShape：注册请求体字段与空 metadata 序列化（{} 而非 null）。
func TestRequestBodyShape(t *testing.T) {
	var gotBody map[string]interface{}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_ = json.NewDecoder(r.Body).Decode(&gotBody)
		_, _ = w.Write([]byte(`{"id":"id-1"}`))
	}))
	defer srv.Close()
	client, _ := velox.NewClient(velox.WithRegistryEndpoint(srv.URL))
	defer client.Close()
	h, err := client.Register(context.Background(), velox.NewRegisterRequest("svc", "127.0.0.1", 9100))
	if err != nil {
		t.Fatalf("Register: %v", err)
	}
	if h.ID() != "id-1" {
		t.Errorf("id = %q", h.ID())
	}
	if gotBody["address"] != "127.0.0.1" {
		t.Errorf("address = %v", gotBody["address"])
	}
	// JSON 数字反序列化为 float64。
	if port, ok := gotBody["port"].(float64); !ok || port != 9100 {
		t.Errorf("port = %v", gotBody["port"])
	}
	md, ok := gotBody["metadata"].(map[string]interface{})
	if !ok || len(md) != 0 {
		t.Errorf("metadata = %v（空 map 须为 {}）", gotBody["metadata"])
	}
}

// TestHeaderInjectionCoverage：注入点覆盖三类 target（S9/AC-8②）与默认零注入（AC-8③）。
func TestHeaderInjectionCoverage(t *testing.T) {
	muH := &headerSink{}
	injector := velox.HeaderInjectorFunc(func(ctx *velox.InjectContext, headers http.Header) {
		muH.record(ctx.Target.String() + "/" + ctx.Operation)
		headers.Set("x-injected", "yes")
	})
	startRegistryMock := func() *httptest.Server {
		return httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if r.Header.Get("x-injected") != "yes" {
				fmt.Fprintf(w, `[]`)
				return
			}
			muH.sawHeader()
			switch {
			case r.Method == http.MethodPost:
				_, _ = w.Write([]byte(`{"id":"id-x"}`))
			default:
				_, _ = w.Write([]byte(`[]`))
			}
		}))
	}
	regSrv := startRegistryMock()
	defer regSrv.Close()
	cfgSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("x-injected") == "yes" {
			muH.sawHeader()
		}
		_, _ = w.Write([]byte(`{"k":1}`))
	}))
	defer cfgSrv.Close()
	meshSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("x-injected") == "yes" {
			muH.sawHeader()
		}
		_, _ = w.Write([]byte(`pong`))
	}))
	defer meshSrv.Close()

	client, _ := velox.NewClient(
		velox.WithRegistryEndpoint(regSrv.URL),
		velox.WithConfigEndpoint(cfgSrv.URL),
		velox.WithMeshEndpoint(meshSrv.URL),
		velox.WithRetryRead(velox.RetryPolicy{MaxAttempts: 1, BaseDelayMs: 1, MaxDelayMs: 2}),
	)
	defer client.Close()
	client.SetHeaderInjector(injector)
	ctx := context.Background()
	if _, err := client.ListServices(ctx); err != nil {
		t.Fatalf("ListServices: %v", err)
	}
	if _, err := client.GetConfig(ctx, "app"); err != nil {
		t.Fatalf("GetConfig: %v", err)
	}
	if _, err := client.Invoke(ctx, velox.NewMeshGet("svc", "")); err != nil {
		t.Fatalf("Invoke: %v", err)
	}
	targets := muH.targets()
	for _, want := range []string{"registry/list_services", "config/get_config", "mesh/mesh_invoke"} {
		if !contains(targets, want) {
			t.Errorf("injected targets missing %s, got %v", want, targets)
		}
	}
}

// TestNoInjectionByDefault：默认不注入任何头（AC-8③）。
func TestNoInjectionByDefault(t *testing.T) {
	var sawHeader int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("x-injected") != "" {
			atomic.AddInt32(&sawHeader, 1)
		}
		_, _ = w.Write([]byte(`[]`))
	}))
	defer srv.Close()
	client, _ := velox.NewClient(velox.WithRegistryEndpoint(srv.URL))
	defer client.Close()
	if _, err := client.ListServices(context.Background()); err != nil {
		t.Fatalf("ListServices: %v", err)
	}
	if atomic.LoadInt32(&sawHeader) != 0 {
		t.Errorf("unexpected injected header count = %d", sawHeader)
	}
}

// ---- 辅助类型 ----

type headerSink struct {
	items  []string
	header int32
}

func (h *headerSink) record(s string) { h.items = append(h.items, s) }
func (h *headerSink) sawHeader()      { atomic.AddInt32(&h.header, 1) }
func (h *headerSink) targets() []string {
	return h.items
}

func contains(list []string, s string) bool {
	for _, v := range list {
		if v == s {
			return true
		}
	}
	return false
}
