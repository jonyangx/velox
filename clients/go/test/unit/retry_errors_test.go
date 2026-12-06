package unit

import (
	"context"
	"net"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	velox "github.com/velox-project/velox-client-go/veloxclient"
)

// 退避算法（语义规格 §2.3 冻结）与错误分类（§2.2 冻结表逐行）。

func TestExponentialDelaySequence(t *testing.T) {
	// delay_n = min(max, base × 2^(n-1))；jitter=off 精确断言（TC-19 口径）。
	p := velox.RetryPolicy{MaxAttempts: 8, BaseDelayMs: 500, MaxDelayMs: 8000, Jitter: false}
	want := []uint64{500, 1000, 2000, 4000, 8000, 8000, 8000, 8000}
	for i, w := range want {
		if got := p.DelayMs(i + 1); got != w {
			t.Errorf("attempt %d delay = %d, want %d", i+1, got, w)
		}
	}
}

func TestExponentialDelayPureFunction(t *testing.T) {
	if got := velox.ExponentialDelayMs(500, 8000, 0); got != 500 { // attempt < 1 → 钳为 1
		t.Errorf("attempt 0 = %d", got)
	}
	if got := velox.ExponentialDelayMs(3, 8000, 3); got != 12 {
		t.Errorf("base 3 attempt 3 = %d", got)
	}
	if got := velox.ExponentialDelayMs(500, 700, 2); got != 700 { // min(max, …)
		t.Errorf("capped = %d", got)
	}
}

func TestApplyFullJitterBounds(t *testing.T) {
	// full jitter ∈ [delay/2, delay]（冻结口径）。
	if got := velox.ApplyFullJitter(0, 0.5); got != 0 {
		t.Errorf("zero delay jitter = %d", got)
	}
	if got := velox.ApplyFullJitter(500, 0); got != 250 { // 下界
		t.Errorf("low = %d", got)
	}
	if got := velox.ApplyFullJitter(500, 0.999); got != 499 {
		t.Errorf("near-high = %d", got)
	}
	for i := 0; i < 200; i++ {
		got := velox.ApplyFullJitter(8000, float64(i%10)/10.0)
		if got < 4000 || got > 8000 {
			t.Fatalf("jitter out of bounds: %d", got)
		}
	}
}

func TestRetryableClassification(t *testing.T) {
	cases := []struct {
		name string
		err  *velox.VeloxError
		want bool
	}{
		{"transport", &velox.VeloxError{Kind: velox.KindTransport, Transport: velox.TransportTimeout, Endpoint: "http://x"}, true},
		{"api_5xx", &velox.VeloxError{Kind: velox.KindApi, Code: "persist_failed", Message: "boom", Status: 500}, true},
		{"api_429", &velox.VeloxError{Kind: velox.KindApi, Code: "too_many_requests", Message: "limited", Status: 429}, true},
		{"api_404", &velox.VeloxError{Kind: velox.KindApi, Code: "instance_not_found", Message: "gone", Status: 404}, false},
		{"api_400", &velox.VeloxError{Kind: velox.KindApi, Code: "invalid_parameter", Message: "bad", Status: 400}, false},
		{"api_404cfg", &velox.VeloxError{Kind: velox.KindApi, Code: "config_not_found", Message: "missing", Status: 404}, false},
		{"unknown", &velox.VeloxError{Kind: velox.KindUnknownResponse, Status: 502, Detail: "html"}, false},
		{"invalid_param", &velox.VeloxError{Kind: velox.KindInvalidParameter, ParamName: "ttl", Reason: "must be >= 1"}, false},
		{"no_snapshot", &velox.VeloxError{Kind: velox.KindNoSnapshot, Endpoint: "http://x"}, false},
		{"closed", velox.ErrClosed, false},
	}
	for _, tc := range cases {
		if got := tc.err.IsRetryable(); got != tc.want {
			t.Errorf("%s: IsRetryable = %v, want %v", tc.name, got, tc.want)
		}
	}
}

func TestErrorInvariants(t *testing.T) {
	e := &velox.VeloxError{Kind: velox.KindApi, Code: "instance_not_found", Message: "gone", Status: 404}
	if e.Code != "instance_not_found" || e.Status != 404 || e.Message != "gone" {
		t.Errorf("api fields = %+v", e)
	}
	if e.IsDegraded() {
		t.Error("IsDegraded must be false for all errors（降级经 Snapshot.Degraded 表达）")
	}
	if velox.ErrClosed.Error() != "client closed" {
		t.Errorf("closed display = %q", velox.ErrClosed.Error())
	}
	// 日志红线（NFR-7）：敏感 header 值脱敏，普通值原样。
	if got := velox.RedactHeaderValue("Authorization", "Bearer secret"); got != "<redacted>" {
		t.Errorf("authorization redacted = %q", got)
	}
	if got := velox.RedactHeaderValue("x-api-key", "k-123"); got != "<redacted>" {
		t.Errorf("x-api-key redacted = %q", got)
	}
	if got := velox.RedactHeaderValue("X-Trace-Id", "t-1"); got != "t-1" {
		t.Errorf("non-sensitive passthrough = %q", got)
	}
	if !velox.IsSensitiveHeader("SET-COOKIE") || velox.IsSensitiveHeader("content-type") {
		t.Error("IsSensitiveHeader case handling wrong")
	}
}

func TestTransportKindClassification(t *testing.T) {
	// 连接拒绝 → ConnectionRefused（占用后立即关闭的端口，dial 必然被拒）。
	srvAddr := closedPortAddr(t)
	_, err := http.Get("http://" + srvAddr + "/")
	if err == nil {
		t.Fatalf("expected dial error")
	}
	if got := classifyOf(err); got != velox.TransportConnectionRefused {
		t.Errorf("refused classify = %s", got)
	}
	// DNS 失败。
	_, err = http.Get("http://this-host-should-not-exist.invalid:1/")
	if err == nil {
		t.Fatalf("expected dns error")
	}
	if got := classifyOf(err); got != velox.TransportDNSFailure {
		t.Errorf("dns classify = %s", got)
	}
	// 超时。
	srv2 := newHangingServer(t)
	client := &http.Client{}
	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	defer cancel()
	req, _ := http.NewRequestWithContext(ctx, http.MethodGet, srv2.URL, nil)
	_, err = client.Do(req)
	if err == nil {
		t.Fatalf("expected timeout")
	}
	if got := classifyOf(err); got != velox.TransportTimeout {
		t.Errorf("timeout classify = %s", got)
	}
}

// ---- 测试辅助（不对外） ----

func closedPortAddr(t *testing.T) string {
	t.Helper()
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	addr := l.Addr().String()
	_ = l.Close() // 立即关闭：后续 dial 连接拒绝
	return addr
}

func newHangingServer(t *testing.T) *httptest.Server {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		time.Sleep(300 * time.Millisecond)
		w.WriteHeader(http.StatusOK)
	}))
	t.Cleanup(srv.Close)
	return srv
}

func classifyOf(err error) velox.TransportKind {
	// 经 Client 内部同款分类函数：通过导出包装保持一致口径。
	return velox.ClassifyTransport(err)
}
