package e2e

import (
	"context"
	"net/http"
	"strings"
	"sync"
	"testing"
	"time"

	velox "github.com/velox-project/velox-client-go/veloxclient"
)

type stubLogger struct {
	mu     sync.Mutex
	events []struct {
		ev     velox.ClientEvent
		detail string
	}
}

func (l *stubLogger) Event(ev velox.ClientEvent, detail string) {
	l.mu.Lock()
	l.events = append(l.events, struct {
		ev     velox.ClientEvent
		detail string
	}{ev: ev, detail: detail})
	l.mu.Unlock()
}

func (l *stubLogger) has(ev velox.ClientEvent) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	for _, e := range l.events {
		if e.ev == ev {
			return true
		}
	}
	return false
}

func (l *stubLogger) hasDetail(substr string) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	for _, e := range l.events {
		if strings.Contains(e.detail, substr) {
			return true
		}
	}
	return false
}

func fastRetry(maxAttempts int) velox.RetryPolicy {
	return velox.RetryPolicy{MaxAttempts: maxAttempts, BaseDelayMs: 10, MaxDelayMs: 40, Jitter: false}
}

func waitUntil(timeout time.Duration, pred func() bool) bool {
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if pred() {
			return true
		}
		time.Sleep(20 * time.Millisecond)
	}
	return pred()
}

// ============================================================================
// K1：配置与地址解析（构造参数 > 环境变量 > 默认值；非法参数构造期拒绝）
// ============================================================================

func TestK1_SettingsResolutionAndValidation(t *testing.T) {
	t.Setenv("VELOX_CLIENT__REGISTRY_ENDPOINT", "http://10.9.9.9:18300")
	t.Setenv("VELOX_CLIENT__CONFIG_ENDPOINT", "")
	t.Setenv("VELOX_CLIENT__MESH_ENDPOINT", "")

	s, err := velox.NewSettings()
	if err != nil {
		t.Fatalf("NewSettings: %v", err)
	}
	if s.RegistryEndpoint != "http://10.9.9.9:18300" {
		t.Fatalf("env 应覆盖默认，实际 %s", s.RegistryEndpoint)
	}
	if s.ConfigEndpoint != "http://127.0.0.1:8200" || s.MeshEndpoint != "http://127.0.0.1:8100" {
		t.Fatalf("缺省端点应取默认：%s / %s", s.ConfigEndpoint, s.MeshEndpoint)
	}
	if s.HeartbeatIntervalSecs != 10 {
		t.Fatalf("默认心跳间隔应为 ttl/3=10，实际 %d", s.HeartbeatIntervalSecs)
	}

	s2, err := velox.NewSettings(velox.WithRegistryEndpoint("http://127.0.0.1:1"))
	if err != nil || s2.RegistryEndpoint != "http://127.0.0.1:1" {
		t.Fatalf("构造参数应优先于 env：%v / %s", err, s2.RegistryEndpoint)
	}

	badOpts := [][]velox.Option{
		{velox.WithRegistryEndpoint("not-a-url")},
		{velox.WithHeartbeatTTLSecs(3), velox.WithHeartbeatIntervalSecs(3)},
		{velox.WithWatchTimeoutSecs(301)},
		{velox.WithConfigPollIntervalMs(0)},
		{velox.WithRetryRead(fastRetry(0))},
	}
	for i, opts := range badOpts {
		_, err := velox.NewSettings(opts...)
		ve, ok := err.(*velox.VeloxError)
		if !ok || ve.Kind != velox.KindInvalidParameter {
			t.Errorf("case %d: 期望 KindInvalidParameter，实际 %v", i, err)
		}
	}
}

// ============================================================================
// K2：注册生命周期（register → 自动心跳 → 幂等 deregister → 404 终态停任务 → persist_failed → Close）
// ============================================================================

func TestK2_LifecycleAgainstMockRegistry(t *testing.T) {
	reg := startMockRegistry()
	defer reg.Close()

	logger := &stubLogger{}
	c, err := velox.NewClient(
		velox.WithRegistryEndpoint(reg.URL()),
		velox.WithHeartbeatTTLSecs(3),
		velox.WithHeartbeatIntervalSecs(1),
		velox.WithRetryRead(fastRetry(5)),
		velox.WithRetryWrite(fastRetry(1)),
	)
	if err != nil {
		t.Fatalf("NewClient: %v", err)
	}
	c.SetLogger(logger)

	ctx := context.Background()
	h, err := c.Register(ctx, velox.NewRegisterRequest("k2-svc", "127.0.0.1", 9100).WithMetadata("zone", "az1"))
	if err != nil {
		t.Fatalf("Register: %v", err)
	}
	if !logger.has(velox.EventRegisterOk) {
		t.Fatalf("期望记录 E1_register_ok")
	}
	list, err := c.ListInstances(ctx, "k2-svc", true)
	if err != nil || len(list) != 1 || list[0].ID != h.ID() || list[0].Metadata["zone"] != "az1" {
		t.Fatalf("ListInstances 不符：err=%v list=%+v", err, list)
	}

	// 自动心跳
	if !waitUntil(3*time.Second, func() bool {
		for _, r := range reg.recordedRequests() {
			if r.Method == http.MethodPut && strings.HasSuffix(r.Path, "/heartbeat") {
				return true
			}
		}
		return false
	}) {
		t.Fatalf("未观察到自动心跳 PUT 请求")
	}

	// 幂等 deregister
	out1, err := c.Deregister(ctx, h)
	if err != nil || out1 != velox.Deregistered {
		t.Fatalf("首次 Deregister: out=%v err=%v", out1, err)
	}
	before := reg.requestCount()
	out2, err := c.Deregister(ctx, h)
	if err != nil || out2 != velox.AlreadyDeregistered {
		t.Fatalf("重复 Deregister: out=%v err=%v", out2, err)
	}
	if reg.requestCount() != before {
		t.Fatalf("本地幂等 deregister 不应发送请求")
	}

	// 404 instance_not_found 终态停心跳任务
	h2, err := c.Register(ctx, velox.NewRegisterRequest("k2-svc", "127.0.0.1", 9101))
	if err != nil {
		t.Fatalf("Register h2: %v", err)
	}
	reg.setHeartbeat404(true)
	if !waitUntil(3*time.Second, func() bool {
		return logger.hasDetail("terminal: instance_not_found")
	}) {
		t.Fatalf("心跳 404 未触发 E3 终态事件")
	}
	reg.setHeartbeat404(false)

	// persist_failed 快速失败（1 次请求 + E5）
	reg.setPersistFailed(true)
	beforeFail := reg.requestCount()
	_, err = c.Register(ctx, velox.NewRegisterRequest("k2-svc", "127.0.0.1", 9102))
	ve, ok := err.(*velox.VeloxError)
	if !ok || ve.Kind != velox.KindApi || ve.Code != "persist_failed" || ve.Status != 500 {
		t.Fatalf("期望 Api 500 persist_failed，实际 %v", err)
	}
	if reg.requestCount()-beforeFail != 1 || !logger.has(velox.EventWriteFailFast) {
		t.Fatalf("写失败应快速失败 1 次并发 E5")
	}
	reg.setPersistFailed(false)

	_, _ = c.Deregister(ctx, h2)
	c.Close()
	if _, err := c.ListServices(ctx); err != velox.ErrClosed {
		t.Fatalf("Close 后调用应返回 ErrClosed，实际 %v", err)
	}
}

// ============================================================================
// K3：服务发现与降级（直连 / 缓存 / 故障只读降级 / NoSnapshot / 恢复刷新）
// ============================================================================

func TestK3_DiscoveryCacheDegradeAndRecovery(t *testing.T) {
	reg := startMockRegistry()
	defer reg.Close()
	reg.setServiceInstances("k3-svc", []mockInstance{{
		ID: "i-1", Service: "k3-svc", Address: "10.0.0.1", Port: 9000, Metadata: map[string]string{}, Healthy: true,
	}})

	logger := &stubLogger{}
	c, err := velox.NewClient(
		velox.WithRegistryEndpoint(reg.URL()),
		velox.WithRetryRead(fastRetry(1)),
		velox.WithSnapshotCache(velox.SnapshotCacheSetting{Enabled: true, MaxStalenessSecs: 0}),
	)
	if err != nil {
		t.Fatalf("NewClient: %v", err)
	}
	defer c.Close()
	c.SetLogger(logger)

	ctx := context.Background()
	svcs, err := c.ListServices(ctx)
	if err != nil || len(svcs) != 1 || svcs[0] != "k3-svc" {
		t.Fatalf("ListServices: %v %v", svcs, err)
	}
	live, err := c.ListInstancesCached(ctx, "k3-svc", true)
	if err != nil || live.Degraded || len(live.Data) != 1 {
		t.Fatalf("首次缓存读: %+v err=%v", live, err)
	}

	// 控制面故障 + 超过 max_staleness(0ms) → 只读降级
	reg.setUnavailable(true)
	time.Sleep(5 * time.Millisecond)
	degraded, err := c.ListInstancesCached(ctx, "k3-svc", true)
	if err != nil || !degraded.Degraded || degraded.Data[0].Address != "10.0.0.1" {
		t.Fatalf("期望降级快照：%+v err=%v", degraded, err)
	}
	if !logger.has(velox.EventDegradedRead) {
		t.Fatalf("期望记录 E4_degraded_read")
	}
	_, err = c.ListInstancesCached(ctx, "never-cached", true)
	if ve, ok := err.(*velox.VeloxError); !ok || ve.Kind != velox.KindNoSnapshot {
		t.Fatalf("未缓存键应返回 NoSnapshot，实际 %v", err)
	}

	// 恢复并刷新
	reg.setUnavailable(false)
	reg.setServiceInstances("k3-svc", []mockInstance{{
		ID: "i-2", Service: "k3-svc", Address: "10.0.0.2", Port: 9001, Metadata: map[string]string{}, Healthy: true,
	}})
	refreshed, err := c.RefreshInstances(ctx, "k3-svc", true)
	if err != nil || len(refreshed) != 1 || refreshed[0].Address != "10.0.0.2" {
		t.Fatalf("RefreshInstances: %+v err=%v", refreshed, err)
	}
}

// ============================================================================
// K4：Watch 订阅（首轮快照 / 空转不回调 / 变更回调 / 503 重连无缝恢复）
// ============================================================================

func TestK4_WatchSessionAgainstMockRegistry(t *testing.T) {
	reg := startMockRegistry()
	defer reg.Close()
	reg.setServiceInstances("k4-svc", []mockInstance{{
		ID: "i-1", Service: "k4-svc", Address: "10.0.0.1", Port: 9000, Metadata: map[string]string{}, Healthy: true,
	}}) // index=1

	logger := &stubLogger{}
	c, err := velox.NewClient(
		velox.WithRegistryEndpoint(reg.URL()),
		velox.WithWatchTimeoutSecs(1),
		velox.WithWatchRequestMarginMs(1000),
		velox.WithRetryRead(fastRetry(5)),
	)
	if err != nil {
		t.Fatalf("NewClient: %v", err)
	}
	defer c.Close()
	c.SetLogger(logger)

	var mu sync.Mutex
	var indices []uint64
	hasIndex := func(want uint64) bool {
		mu.Lock()
		defer mu.Unlock()
		for _, v := range indices {
			if v == want {
				return true
			}
		}
		return false
	}

	w := c.Watch(context.Background(), velox.WatchCallbackFunc(func(ev *velox.ChangeEvent) {
		mu.Lock()
		indices = append(indices, ev.Index)
		mu.Unlock()
	}))
	defer w.Stop()

	if !waitUntil(3*time.Second, func() bool { return hasIndex(1) }) {
		t.Fatalf("首轮未收到 index=1 回调")
	}

	// 空转超过 1 个 watch 超时窗口不应产生新回调
	time.Sleep(1300 * time.Millisecond)
	mu.Lock()
	countAfterIdle := len(indices)
	mu.Unlock()
	if countAfterIdle != 1 {
		t.Fatalf("空转不应回调，实际 %d 次", countAfterIdle)
	}

	// 变更即时回调 index=2
	reg.setServiceInstances("k4-svc", []mockInstance{
		{ID: "i-1", Service: "k4-svc", Address: "10.0.0.1", Port: 9000, Metadata: map[string]string{}, Healthy: true},
		{ID: "i-2", Service: "k4-svc", Address: "10.0.0.2", Port: 9001, Metadata: map[string]string{}, Healthy: true},
	})
	if !waitUntil(2*time.Second, func() bool { return hasIndex(2) }) {
		t.Fatalf("变更未回调 index=2")
	}

	// 503 断线重连（E8）+ 故障期间变更在恢复后无缝纠正回调 index=3
	reg.setUnavailable(true)
	if !waitUntil(3*time.Second, func() bool { return logger.has(velox.EventWatchReconnect) }) {
		t.Fatalf("watch 断线应触发 E8_watch_reconnect")
	}
	reg.setServiceInstances("k4-svc", nil) // index=3
	reg.setUnavailable(false)
	if !waitUntil(3*time.Second, func() bool { return hasIndex(3) }) {
		t.Fatalf("watch 恢复后未回调 index=3")
	}
}

// ============================================================================
// K5：配置读取与轮询（整读/单键/404/429 退避消化与超限/poll 首回调+去重+停止）
// ============================================================================

func TestK5_ConfigReadRateLimitAndPoll(t *testing.T) {
	cfg := startMockConfig()
	defer cfg.Close()
	cfg.setValue("app", "timeout", `{"ms":500}`)
	cfg.setValue("app", "flag", `true`)

	c, err := velox.NewClient(
		velox.WithConfigEndpoint(cfg.URL()),
		velox.WithRetryRead(fastRetry(5)),
	)
	if err != nil {
		t.Fatalf("NewClient: %v", err)
	}
	defer c.Close()

	ctx := context.Background()
	ns, err := c.GetConfig(ctx, "app")
	if err != nil || string(ns["flag"]) != "true" {
		t.Fatalf("GetConfig: %v %v", ns, err)
	}
	raw, err := c.GetConfigKey(ctx, "app", "flag")
	if err != nil || string(raw) != "true" {
		t.Fatalf("GetConfigKey: %s %v", string(raw), err)
	}
	_, err = c.GetConfigKey(ctx, "app", "missing")
	if ve, ok := err.(*velox.VeloxError); !ok || ve.Kind != velox.KindApi || ve.Code != "config_not_found" {
		t.Fatalf("期望 404 config_not_found，实际 %v", err)
	}

	// 429 ×2 → 退避消化成功（3 次请求）
	before := cfg.requestCount()
	cfg.failNext429(2)
	if _, err := c.GetConfigKey(ctx, "app", "flag"); err != nil {
		t.Fatalf("429×2 应退避成功：%v", err)
	}
	if cfg.requestCount()-before != 3 {
		t.Fatalf("期望 3 次请求，实际 %d", cfg.requestCount()-before)
	}

	// 429 ×10 → 5 次后返回最后错误
	before = cfg.requestCount()
	cfg.failNext429(10)
	_, err = c.GetConfig(ctx, "app")
	if ve, ok := err.(*velox.VeloxError); !ok || ve.Code != "too_many_requests" || ve.Status != 429 {
		t.Fatalf("期望 429 too_many_requests，实际 %v", err)
	}
	if cfg.requestCount()-before != 5 {
		t.Fatalf("期望 5 次请求，实际 %d", cfg.requestCount()-before)
	}
	cfg.failNext429(0)

	// poll：首回调 + 去重 + 变更回调 + 停止 + 非法间隔拒绝
	var mu sync.Mutex
	var snapshots []velox.NamespaceValues
	p, err := c.ConfigPoll(ctx, "app", 100, velox.ConfigPollCallbackFunc(func(_ string, v velox.NamespaceValues) {
		mu.Lock()
		snapshots = append(snapshots, v)
		mu.Unlock()
	}))
	if err != nil {
		t.Fatalf("ConfigPoll: %v", err)
	}
	if !waitUntil(2*time.Second, func() bool {
		mu.Lock()
		defer mu.Unlock()
		return len(snapshots) >= 1
	}) {
		t.Fatalf("poll 未触发首次回调")
	}
	time.Sleep(350 * time.Millisecond)
	mu.Lock()
	if len(snapshots) != 1 {
		mu.Unlock()
		t.Fatalf("相同值不应重复回调，实际 %d 次", len(snapshots))
	}
	mu.Unlock()

	cfg.setValue("app", "flag", `false`)
	if !waitUntil(2*time.Second, func() bool {
		mu.Lock()
		defer mu.Unlock()
		return len(snapshots) == 2
	}) {
		t.Fatalf("值变更后未触发二次回调")
	}
	p.Stop()
	time.Sleep(150 * time.Millisecond)
	stoppedAt := cfg.requestCount()
	time.Sleep(350 * time.Millisecond)
	if cfg.requestCount() != stoppedAt {
		t.Fatalf("Stop 后不应继续轮询")
	}
	if _, err := c.ConfigPoll(ctx, "app", 0, velox.ConfigPollCallbackFunc(func(string, velox.NamespaceValues) {})); err == nil {
		t.Fatalf("interval=0 应拒绝")
	}
}

// ============================================================================
// K6：Mesh 代理、错误模型与扩展点（路径拼接 / 默认头与注入头 / 不重试 / Api vs UnknownResponse / 超时）
// ============================================================================

func TestK6_MeshInvokeErrorModelAndHeaderInjection(t *testing.T) {
	mesh := startMockMesh()
	defer mesh.Close()
	mesh.setDefault(meshRespSpec{Status: http.StatusOK, ContentType: "application/json", Body: `{"hello":"world"}`})
	mesh.setService("bad", meshRespSpec{
		Status:      http.StatusNotFound,
		ContentType: "application/json",
		Body:        `{"code":"no_healthy_instance","message":"no healthy instance"}`,
	})
	mesh.setService("raw", meshRespSpec{
		Status:      http.StatusBadGateway,
		ContentType: "text/html",
		Body:        `<html>bad gateway</html>`,
	})
	mesh.setService("slow", meshRespSpec{
		Status:      http.StatusOK,
		ContentType: "application/json",
		Body:        `{"ok":true}`,
		Delay:       800 * time.Millisecond,
	})

	c, err := velox.NewClient(
		velox.WithMeshEndpoint(mesh.URL()),
		velox.WithDefaultHeader("X-Tenant", "t1"),
	)
	if err != nil {
		t.Fatalf("NewClient: %v", err)
	}
	defer c.Close()
	c.SetHeaderInjector(velox.HeaderInjectorFunc(func(ctx *velox.InjectContext, h http.Header) {
		h.Set("Traceparent", "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01")
		h.Set("X-Inject-Target", ctx.Target.String())
	}))

	ctx := context.Background()
	resp, err := c.Invoke(ctx, velox.NewMeshGet("greeter", "api/v1/hello"))
	if err != nil || resp.Status != 200 {
		t.Fatalf("Invoke: %+v err=%v", resp, err)
	}
	var parsed map[string]string
	if err := resp.JSON(&parsed); err != nil || parsed["hello"] != "world" {
		t.Fatalf("resp.JSON: %v %v", parsed, err)
	}
	rec := mesh.recordedRequests()[0]
	if rec.Path != "/proxy/greeter/api/v1/hello" {
		t.Fatalf("path=%s", rec.Path)
	}
	if rec.Headers.Get("X-Tenant") != "t1" || rec.Headers.Get("X-Inject-Target") != "mesh" || rec.Headers.Get("Traceparent") == "" {
		t.Fatalf("headers 未完整注入：%+v", rec.Headers)
	}

	// velox JSON 错误 → Api 且默认不重试（仅 1 次请求）
	before := mesh.requestCount()
	_, err = c.Invoke(ctx, velox.NewMeshGet("bad", ""))
	if ve, ok := err.(*velox.VeloxError); !ok || ve.Kind != velox.KindApi || ve.Code != "no_healthy_instance" || ve.Status != 404 {
		t.Fatalf("期望 Api 404 no_healthy_instance，实际 %v", err)
	}
	if mesh.requestCount()-before != 1 {
		t.Fatalf("mesh 默认不自动重试，实际请求 %d 次", mesh.requestCount()-before)
	}

	// 非 JSON → UnknownResponse
	_, err = c.Invoke(ctx, velox.NewMeshGet("raw", "x"))
	if ve, ok := err.(*velox.VeloxError); !ok || ve.Kind != velox.KindUnknownResponse || ve.Status != 502 {
		t.Fatalf("期望 UnknownResponse 502，实际 %v", err)
	}

	// 慢响应 + 短超时 → Transport
	timeoutCtx, cancel := context.WithTimeout(ctx, 200*time.Millisecond)
	defer cancel()
	_, err = c.Invoke(timeoutCtx, velox.NewMeshGet("slow", ""))
	if ve, ok := err.(*velox.VeloxError); !ok || ve.Kind != velox.KindTransport {
		t.Fatalf("期望 Transport 超时错误，实际 %v", err)
	}
}
