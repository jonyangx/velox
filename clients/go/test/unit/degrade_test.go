package unit

import (
	"context"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"

	velox "github.com/velox-project/velox-client-go/veloxclient"
)

// 快照缓存与降级（S4/AC-3③/AC-9①/TC-22 口径）。

func instancesHandler(counter *int32, failAfter int32) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/registry/services/svc/instances" {
			if r.Method == http.MethodPost {
				_, _ = w.Write([]byte(`{"id":"id-1"}`))
				return
			}
			w.WriteHeader(http.StatusNotFound)
			_, _ = w.Write([]byte(`{"code":"service_not_found","message":"x"}`))
			return
		}
		if atomic.AddInt32(counter, 1) > failAfter {
			w.WriteHeader(http.StatusInternalServerError)
			_, _ = w.Write([]byte(`{"code":"persist_failed","message":"down"}`))
			return
		}
		_, _ = w.Write([]byte(`[{"id":"i1","service":"svc","address":"127.0.0.1","port":9001,` +
			`"metadata":{},"seconds_since_heartbeat":1,"healthy":true}]`))
	}
}

func cachedClient(t *testing.T, srvURL string, maxStalenessSecs uint64) *velox.Client {
	t.Helper()
	return newTestClient(t, srvURL,
		velox.WithSnapshotCache(velox.SnapshotCacheSetting{Enabled: true, MaxStalenessSecs: maxStalenessSecs}),
	)
}

// TestSnapshotCacheHit：二次读取命中快照 + 显式刷新生效（S4①②/AC-3③）。
func TestSnapshotCacheHit(t *testing.T) {
	var counter int32
	srv := httptest.NewServer(instancesHandler(&counter, 1<<30))
	defer srv.Close()
	client := cachedClient(t, srv.URL, 30)
	defer client.Close()
	ctx := context.Background()

	first, err := client.ListInstancesCached(ctx, "svc", true)
	if err != nil || first.Degraded || len(first.Data) != 1 {
		t.Fatalf("first read = %+v/%v", first, err)
	}
	second, err := client.ListInstancesCached(ctx, "svc", true)
	if err != nil || second.Degraded {
		t.Fatalf("second read = %+v/%v", second, err)
	}
	if second.FetchedAtMs != first.FetchedAtMs {
		t.Error("second read must hit snapshot (same fetched_at)")
	}
	if n := atomic.LoadInt32(&counter); n != 1 {
		t.Errorf("live hits = %d, want 1（二次读命中快照）", n)
	}
	if _, err := client.RefreshInstances(ctx, "svc", true); err != nil {
		t.Fatalf("RefreshInstances: %v", err)
	}
	if n := atomic.LoadInt32(&counter); n != 2 {
		t.Errorf("live hits after refresh = %d, want 2（显式刷新强制 live）", n)
	}
}

// TestDegradedRead：live 失败且有缓存 → 降级快照带标识 + E4（S4③/AC-9①）。
func TestDegradedRead(t *testing.T) {
	var counter int32
	srv := httptest.NewServer(instancesHandler(&counter, 1))
	defer srv.Close()
	// max_staleness=0：仅「拉取时刻」内命中 → 第二次读必触发 live → live 失败 → 降级。
	client := cachedClient(t, srv.URL, 0)
	logger := &recordingLogger{}
	client.SetLogger(logger)
	defer client.Close()
	ctx := context.Background()

	if _, err := client.ListInstancesCached(ctx, "svc", true); err != nil {
		t.Fatalf("first read: %v", err)
	}
	time.Sleep(5 * time.Millisecond) // 确保缓存条目年龄 > 0
	got, err := client.ListInstancesCached(ctx, "svc", true)
	if err != nil {
		t.Fatalf("degraded read: %v", err)
	}
	if !got.Degraded || len(got.Data) != 1 {
		t.Errorf("degraded snapshot = %+v, want degraded=true with cached data", got)
	}
	if !logger.has(velox.EventDegradedRead.String()) {
		t.Errorf("E4 missing, events=%v", logger.events)
	}
}

// TestNoSnapshot：live 失败且无缓存 → NoSnapshot 明确错误（TC-22）。
func TestNoSnapshot(t *testing.T) {
	var counter int32
	srv := httptest.NewServer(instancesHandler(&counter, 0)) // 一直失败
	defer srv.Close()
	client := cachedClient(t, srv.URL, 30)
	defer client.Close()
	_, err := client.ListInstancesCached(context.Background(), "svc", true)
	ve, ok := err.(*velox.VeloxError)
	if !ok || ve.Kind != velox.KindNoSnapshot {
		t.Fatalf("err = %v, want KindNoSnapshot", err)
	}
}

// TestCacheDisabled：未启用缓存时 cached API 拒绝（语义规格 §8②）。
func TestCacheDisabled(t *testing.T) {
	var counter int32
	srv := httptest.NewServer(instancesHandler(&counter, 1<<30))
	defer srv.Close()
	client := newTestClient(t, srv.URL) // 无缓存
	defer client.Close()
	_, err := client.ListInstancesCached(context.Background(), "svc", true)
	ve, ok := err.(*velox.VeloxError)
	if !ok || ve.Kind != velox.KindInvalidParameter {
		t.Fatalf("err = %v, want KindInvalidParameter（cache disabled）", err)
	}
}
