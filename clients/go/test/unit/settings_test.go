package unit

import (
	"testing"

	velox "github.com/velox-project/velox-client-go/veloxclient"
)

// 设置表（语义规格 §1.1）：默认值 / 校验 / 地址优先级（TC-17 口径）。

func TestSettingsDefaults(t *testing.T) {
	s, err := velox.NewSettings()
	if err != nil {
		t.Fatalf("NewSettings: %v", err)
	}
	if s.RegistryEndpoint != "http://127.0.0.1:8300" {
		t.Errorf("registry default = %q", s.RegistryEndpoint)
	}
	if s.ConfigEndpoint != "http://127.0.0.1:8200" {
		t.Errorf("config default = %q", s.ConfigEndpoint)
	}
	if s.MeshEndpoint != "http://127.0.0.1:8100" {
		t.Errorf("mesh default = %q", s.MeshEndpoint)
	}
	if s.HeartbeatTTLSecs != 30 {
		t.Errorf("ttl default = %d", s.HeartbeatTTLSecs)
	}
	if s.HeartbeatIntervalSecs != 10 { // ttl/3 = 10（AC-2⑤）
		t.Errorf("interval default = %d, want 10", s.HeartbeatIntervalSecs)
	}
	if s.RequestTimeoutMs != 5000 {
		t.Errorf("request timeout default = %d", s.RequestTimeoutMs)
	}
	if s.WatchTimeoutSecs != 30 || s.WatchRequestMarginMs != 5000 {
		t.Errorf("watch defaults = %d/%d", s.WatchTimeoutSecs, s.WatchRequestMarginMs)
	}
	if s.ConfigPollIntervalMs != 30000 {
		t.Errorf("poll default = %d", s.ConfigPollIntervalMs)
	}
	if s.RetryRead.MaxAttempts != 5 || s.RetryRead.BaseDelayMs != 500 || s.RetryRead.MaxDelayMs != 8000 || !s.RetryRead.Jitter {
		t.Errorf("retry read default = %+v", s.RetryRead)
	}
	if s.RetryWrite.MaxAttempts != 1 || s.RetryMesh.MaxAttempts != 1 {
		t.Errorf("write/mesh default attempts = %d/%d, want 1/1", s.RetryWrite.MaxAttempts, s.RetryMesh.MaxAttempts)
	}
	if s.WatchHTTPTimeoutMs() != 35000 {
		t.Errorf("watch http timeout = %d, want 35000", s.WatchHTTPTimeoutMs())
	}
}

func TestSettingsIntervalDefaults(t *testing.T) {
	cases := []struct {
		ttl, want uint64
	}{
		{30, 10},
		{6, 2},
		{3, 1},
		{2, 1}, // (2/3).max(1) = 1
		{1, 1}, // 显式覆盖也必须满足 1 ≤ x < 1 → 不可能；默认路径 max(0,1)=1
	}
	for _, tc := range cases {
		s, err := velox.NewSettings(velox.WithHeartbeatTTLSecs(tc.ttl))
		if err != nil {
			t.Fatalf("ttl=%d: %v", tc.ttl, err)
		}
		if s.HeartbeatIntervalSecs != tc.want {
			t.Errorf("ttl=%d interval = %d, want %d", tc.ttl, s.HeartbeatIntervalSecs, tc.want)
		}
	}
}

func TestSettingsEnvAndExplicitPriority(t *testing.T) {
	// env > 默认
	t.Setenv("VELOX_CLIENT__REGISTRY_ENDPOINT", "http://10.0.0.1:9000")
	s, err := velox.NewSettings()
	if err != nil {
		t.Fatalf("env: %v", err)
	}
	if s.RegistryEndpoint != "http://10.0.0.1:9000" {
		t.Errorf("env override = %q", s.RegistryEndpoint)
	}
	// 构造参数 > env（TC-17③）
	s, err = velox.NewSettings(velox.WithRegistryEndpoint("http://10.9.9.9:7000"))
	if err != nil {
		t.Fatalf("explicit: %v", err)
	}
	if s.RegistryEndpoint != "http://10.9.9.9:7000" {
		t.Errorf("explicit override = %q, want explicit wins", s.RegistryEndpoint)
	}
}

func TestSettingsTrailingSlashTrimmed(t *testing.T) {
	s, err := velox.NewSettings(velox.WithMeshEndpoint("http://127.0.0.1:8100/"))
	if err != nil {
		t.Fatalf("NewSettings: %v", err)
	}
	if s.MeshEndpoint != "http://127.0.0.1:8100" {
		t.Errorf("trailing slash = %q", s.MeshEndpoint)
	}
}

func TestSettingsInvalidParams(t *testing.T) {
	cases := []struct {
		name string
		opts []velox.Option
	}{
		{"ttl_zero", []velox.Option{velox.WithHeartbeatTTLSecs(0)}},
		{"interval_eq_ttl", []velox.Option{velox.WithHeartbeatTTLSecs(6), velox.WithHeartbeatIntervalSecs(6)}},
		{"interval_gt_ttl", []velox.Option{velox.WithHeartbeatTTLSecs(6), velox.WithHeartbeatIntervalSecs(7)}},
		{"interval_zero", []velox.Option{velox.WithHeartbeatTTLSecs(6), velox.WithHeartbeatIntervalSecs(0)}},
		{"timeout_zero", []velox.Option{velox.WithRequestTimeoutMs(0)}},
		{"watch_zero", []velox.Option{velox.WithWatchTimeoutSecs(0)}},
		{"watch_301", []velox.Option{velox.WithWatchTimeoutSecs(301)}},
		{"poll_zero", []velox.Option{velox.WithConfigPollIntervalMs(0)}},
		{"bad_url", []velox.Option{velox.WithRegistryEndpoint("not-a-url")}},
		{"non_http_scheme", []velox.Option{velox.WithConfigEndpoint("ftp://127.0.0.1:8200")}},
		{"no_host", []velox.Option{velox.WithMeshEndpoint("http://")}},
		{"retry_zero", []velox.Option{velox.WithRetryRead(velox.RetryPolicy{MaxAttempts: 0})}},
	}
	for _, tc := range cases {
		_, err := velox.NewSettings(tc.opts...)
		ve, ok := err.(*velox.VeloxError)
		if !ok || ve.Kind != velox.KindInvalidParameter {
			t.Errorf("%s: err = %v, want KindInvalidParameter", tc.name, err)
		}
	}
}
