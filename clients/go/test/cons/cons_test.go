//go:build cons

// 跨语言一致断言场景（S1–S11 中无需控制核心生命周期的直接子集）。
// 运行方式：bash clients/go/scripts/e2e.sh（三步编排：探测/起核心 → cons 测试 → 按需停核心）。
// 需要停核心/kill 实例的场景（S2 心跳容错、S10 控制面故障）由 TA 的 e2e 编排驱动，不在本文件内自动执行。
package cons

import (
	"context"
	"net/http"
	"os"
	"testing"
	"time"

	velox "github.com/velox-project/velox-client-go/veloxclient"
)

func endpoints() (string, string, string) {
	reg := envOr("VELOX_CONS_REGISTRY", "http://127.0.0.1:8300")
	cfg := envOr("VELOX_CONS_CONFIG", "http://127.0.0.1:8200")
	mesh := envOr("VELOX_CONS_MESH", "http://127.0.0.1:8100")
	return reg, cfg, mesh
}

func envOr(k, d string) string {
	if v := os.Getenv(k); v != "" {
		return v
	}
	return d
}

// requireCore 核心不可达时跳过（e2e.sh 已负责起核心；防御性双保险）。
func requireCore(t *testing.T) (string, string, string) {
	t.Helper()
	reg, cfg, mesh := endpoints()
	if !healthy(reg) {
		t.Skipf("core registry not healthy at %s", reg)
	}
	return reg, cfg, mesh
}

func healthy(endpoint string) bool {
	resp, err := http.Get(endpoint + "/healthz")
	if err != nil {
		return false
	}
	defer resp.Body.Close()
	return resp.StatusCode == 200
}

// S1 生命周期：register 可见 → ≥2 心跳周期（间隔≈ttl/3）→ graceful deregister 无残留。
func TestS1Lifecycle(t *testing.T) {
	reg, _, _ := requireCore(t)
	client, err := velox.NewClient(velox.WithRegistryEndpoint(reg),
		velox.WithHeartbeatTTLSecs(6), velox.WithHeartbeatIntervalSecs(2))
	if err != nil {
		t.Fatalf("NewClient: %v", err)
	}
	defer client.Close()
	ctx := context.Background()
	h, err := client.Register(ctx, velox.NewRegisterRequest("cons-go-svc", "127.0.0.1", 9201).
		WithMetadata("lang", "go"))
	if err != nil {
		t.Fatalf("Register: %v", err)
	}
	instances, err := client.ListInstances(ctx, "cons-go-svc", true)
	if err != nil || len(instances) != 1 {
		t.Fatalf("register visible: %v/%d", err, len(instances))
	}
	time.Sleep(4500 * time.Millisecond) // ≥2 心跳周期（间隔 2s）
	instances, err = client.ListInstances(ctx, "cons-go-svc", true)
	if err != nil || len(instances) != 1 || !instances[0].Healthy {
		t.Fatalf("healthy after 2 heartbeats: %v/%+v", err, instances)
	}
	if _, err := client.Deregister(ctx, h); err != nil {
		t.Fatalf("Deregister: %v", err)
	}
	time.Sleep(200 * time.Millisecond)
	// S1③ 注销无残留：registry 在服务最后一个实例注销后删除服务条目
	// （velox-registry/src/registry.rs:255 既有语义），404 service_not_found 与空列表均判通过。
	instances, err = client.ListInstances(ctx, "cons-go-svc", true)
	if err != nil {
		ve, ok := err.(*velox.VeloxError)
		if !ok || ve.Kind != velox.KindApi || ve.Code != "service_not_found" {
			t.Fatalf("post-deregister list: %v", err)
		}
	} else if len(instances) != 0 {
		t.Errorf("residual instances after deregister: %d", len(instances))
	}
}

// S3 发现过滤：自带夹具（2 服务 3 实例；BUG-4 修复：不依赖 S1 注册残留）→
// 服务列表 / 全量列表 / healthy 过滤正确。静态实例的「不健康」收敛由 registry TTL 决定，
// 测试窗口内只断言确定性关系（healthy ⊆ 全量、维持心跳实例必在 healthy 列表）。
func TestS3DiscoveryFilter(t *testing.T) {
	reg, _, _ := requireCore(t)
	client, _ := velox.NewClient(velox.WithRegistryEndpoint(reg),
		velox.WithHeartbeatTTLSecs(6), velox.WithHeartbeatIntervalSecs(2))
	defer client.Close()
	ctx := context.Background()
	kept, err := client.Register(ctx, velox.NewRegisterRequest("cons-go-svc-a", "127.0.0.1", 9301).
		WithMetadata("fixture", "kept"))
	if err != nil {
		t.Fatalf("Register kept: %v", err)
	}
	stale, err := client.Register(ctx, velox.NewRegisterRequest("cons-go-svc-a", "127.0.0.1", 9302).
		WithMetadata("fixture", "stale"))
	if err != nil {
		t.Fatalf("Register stale: %v", err)
	}
	svcB, err := client.Register(ctx, velox.NewRegisterRequest("cons-go-svc-b", "127.0.0.1", 9303))
	if err != nil {
		t.Fatalf("Register svc-b: %v", err)
	}
	// 服务列表包含两个夹具服务。
	services, err := client.ListServices(ctx)
	if err != nil {
		t.Fatalf("ListServices: %v", err)
	}
	foundA, foundB := false, false
	for _, s := range services {
		if s == "cons-go-svc-a" {
			foundA = true
		}
		if s == "cons-go-svc-b" {
			foundB = true
		}
	}
	if !foundA || !foundB {
		t.Errorf("service list missing fixtures: foundA=%v foundB=%v in %v", foundA, foundB, services)
	}
	// 全量列表 ⊇ 注册实例。
	all, err := client.ListInstances(ctx, "cons-go-svc-a", false)
	if err != nil {
		t.Fatalf("ListInstances all: %v", err)
	}
	seenKept, seenStale := false, false
	for _, i := range all {
		if i.ID == kept.ID() {
			seenKept = true
		}
		if i.ID == stale.ID() {
			seenStale = true
		}
	}
	if !seenKept || !seenStale {
		t.Errorf("all list missing fixtures: seenKept=%v seenStale=%v in %+v", seenKept, seenStale, all)
	}
	// healthy 过滤：⊆ 全量，且维持心跳实例必在列表（注册即心跳，TTL 内必健康）。
	healthy, err := client.ListInstances(ctx, "cons-go-svc-a", true)
	if err != nil {
		t.Fatalf("ListInstances healthy: %v", err)
	}
	if len(healthy) > len(all) {
		t.Errorf("healthy(%d) > all(%d)", len(healthy), len(all))
	}
	keptHealthy := false
	for _, i := range healthy {
		if i.ID == kept.ID() {
			keptHealthy = true
		}
		if !i.Healthy {
			t.Errorf("healthy filter returned unhealthy instance: %+v", i)
		}
	}
	if !keptHealthy {
		t.Errorf("heartbeat-maintained instance missing from healthy list: %+v", healthy)
	}
	// 收尾清理（服务条目清理 404 容忍，语义同 S1③）。
	for _, h := range []*velox.InstanceHandle{kept, stale, svcB} {
		if _, err := client.Deregister(ctx, h); err != nil {
			ve, ok := err.(*velox.VeloxError)
			if !ok || ve.Kind != velox.KindApi || ve.Code != "service_not_found" {
				t.Errorf("cleanup deregister %s: %v", h.Service(), err)
			}
		}
	}
}

// S5 watch 四分支：首轮快照回调 + 变更回调（挂起空转/钳制由单测与核心契约保证）。
func TestS5WatchFourBranches(t *testing.T) {
	reg, _, _ := requireCore(t)
	client, _ := velox.NewClient(velox.WithRegistryEndpoint(reg),
		velox.WithWatchTimeoutSecs(2))
	defer client.Close()
	got := make(chan uint64, 4)
	client.Watch(context.Background(), velox.WatchCallbackFunc(func(e *velox.ChangeEvent) {
		select {
		case got <- e.Index:
		default:
		}
	}))
	select {
	case idx := <-got:
		if idx == 0 {
			t.Errorf("first snapshot index = 0")
		}
	case <-time.After(5 * time.Second):
		t.Fatalf("no watch snapshot within 5s")
	}
	select {
	case idx := <-got:
		_ = idx
	case <-time.After(6 * time.Second):
		t.Fatalf("no second watch event within 6s（变更传播缺失）")
	}
}

// S6 配置读取：ns 整读 + 单键一致（fixture 由 e2e 编排写入）。
func TestS6ConfigRead(t *testing.T) {
	_, cfg, _ := requireCore(t)
	client, _ := velox.NewClient(velox.WithConfigEndpoint(cfg))
	defer client.Close()
	ctx := context.Background()
	vals, err := client.GetConfig(ctx, "cons-fixture")
	if err != nil {
		t.Fatalf("GetConfig: %v", err)
	}
	key, err := client.GetConfigKey(ctx, "cons-fixture", "greeting")
	if err != nil {
		t.Fatalf("GetConfigKey: %v", err)
	}
	if string(vals["greeting"]) != string(key) {
		t.Errorf("namespace vs key mismatch: %s vs %s", vals["greeting"], key)
	}
}

// S7 mesh 调用：服务名调用 2xx（目标为 demo-provider，由 e2e 编排起）。
func TestS7MeshInvoke(t *testing.T) {
	_, _, mesh := requireCore(t)
	client, _ := velox.NewClient(velox.WithMeshEndpoint(mesh))
	defer client.Close()
	resp, err := client.Invoke(context.Background(), velox.NewMeshGet("demo-provider", "api/v1/greeting/velox"))
	if err != nil {
		t.Fatalf("Invoke: %v", err)
	}
	if resp.Status != 200 {
		t.Errorf("mesh status = %d, want 200", resp.Status)
	}
}

// S8 错误归一：稳定 code 透传可分支（对核心真实 404）。
func TestS8ErrorNormalization(t *testing.T) {
	reg, cfg, _ := requireCore(t)
	ctx := context.Background()
	client, _ := velox.NewClient(velox.WithRegistryEndpoint(reg), velox.WithConfigEndpoint(cfg))
	defer client.Close()
	_, err := client.ListInstances(ctx, "no-such-service-cons", true)
	ve, ok := err.(*velox.VeloxError)
	if !ok || ve.Kind != velox.KindApi || ve.Code != "service_not_found" {
		t.Fatalf("err = %v, want Api service_not_found", err)
	}
	_, err = client.GetConfig(ctx, "no-such-ns-cons")
	ve, ok = err.(*velox.VeloxError)
	if !ok || ve.Code != "config_not_found" {
		t.Fatalf("err = %v, want config_not_found", err)
	}
}

// S11 幂等与边界：重复 deregister 幂等；重复 register 新实例。
func TestS11IdempotencyAndBoundaries(t *testing.T) {
	reg, _, _ := requireCore(t)
	client, _ := velox.NewClient(velox.WithRegistryEndpoint(reg),
		velox.WithHeartbeatTTLSecs(30), velox.WithHeartbeatIntervalSecs(10))
	defer client.Close()
	ctx := context.Background()
	h, err := client.Register(ctx, velox.NewRegisterRequest("cons-go-svc2", "127.0.0.1", 9202))
	if err != nil {
		t.Fatalf("Register: %v", err)
	}
	if _, err := client.Deregister(ctx, h); err != nil {
		t.Fatalf("Deregister#1: %v", err)
	}
	outcome, err := client.Deregister(ctx, h)
	if err != nil || outcome != velox.AlreadyDeregistered {
		t.Fatalf("Deregister#2 = %v/%v, want AlreadyDeregistered", outcome, err)
	}
	h2, err := client.Register(ctx, velox.NewRegisterRequest("cons-go-svc2", "127.0.0.1", 9202))
	if err != nil {
		t.Fatalf("Register#2: %v", err)
	}
	if h.ID() == h2.ID() {
		t.Error("repeated register must create new instance id")
	}
	_, _ = client.Deregister(ctx, h2)
}
