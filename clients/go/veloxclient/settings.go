package veloxclient

import (
	"fmt"
	"net/url"
	"os"
	"strings"
)

// SnapshotCacheSetting 快照缓存设置（默认禁用；语义规格 §1.1）。
type SnapshotCacheSetting struct {
	// Enabled 是否启用缓存：二次读取命中快照；超过 MaxStalenessSecs 触发 live 刷新，失败则降级。
	Enabled bool
	// RefreshIntervalSecs 后台刷新间隔秒（0 = 未启用后台刷新；启用时须 ≥1）。
	RefreshIntervalSecs uint64
	// MaxStalenessSecs 最大陈旧容忍秒（显式传值；推荐默认 30，与语义规格 §1.1 一致；
	// 0 = 仅命中「拉取时刻」内的条目，供降级断言测试）。
	MaxStalenessSecs uint64
}

// Settings 客户端设置（语义规格 §1.1 设置表；默认值经 NewSettings 校验）。
type Settings struct {
	RegistryEndpoint      string
	ConfigEndpoint        string
	MeshEndpoint          string
	HeartbeatTTLSecs      uint64
	HeartbeatIntervalSecs uint64
	RequestTimeoutMs      uint64
	WatchTimeoutSecs      uint64
	WatchRequestMarginMs  uint64
	RetryRead             RetryPolicy
	RetryWrite            RetryPolicy
	RetryMesh             RetryPolicy
	SnapshotCache         SnapshotCacheSetting
	ConfigPollIntervalMs  uint64
	DefaultHeaders        []Header
}

// Header 默认 header 键值对（按序追加）。
type Header struct {
	Name  string
	Value string
}

// WatchHTTPTimeoutMs watch HTTP 读超时毫秒（watch_timeout_secs*1000 + margin；语义规格 §4）。
func (s *Settings) WatchHTTPTimeoutMs() uint64 {
	return s.WatchTimeoutSecs*1000 + s.WatchRequestMarginMs
}

// settingsBuilder 设置构建器（未设置项走 env > 默认）。
type settingsBuilder struct {
	registryEndpoint      *string
	configEndpoint        *string
	meshEndpoint          *string
	heartbeatTTLSecs      *uint64
	heartbeatIntervalSecs *uint64
	requestTimeoutMs      *uint64
	watchTimeoutSecs      *uint64
	watchRequestMarginMs  *uint64
	retryRead             *RetryPolicy
	retryWrite            *RetryPolicy
	retryMesh             *RetryPolicy
	snapshotCache         *SnapshotCacheSetting
	configPollIntervalMs  *uint64
	defaultHeaders        []Header
}

// Option 客户端设置选项（函数式）。
type Option func(*settingsBuilder)

// WithRegistryEndpoint 设置 registry 地址（覆盖 env 与默认值）。
func WithRegistryEndpoint(v string) Option {
	return func(b *settingsBuilder) { b.registryEndpoint = &v }
}

// WithConfigEndpoint 设置 config 地址。
func WithConfigEndpoint(v string) Option { return func(b *settingsBuilder) { b.configEndpoint = &v } }

// WithMeshEndpoint 设置 mesh 数据面地址。
func WithMeshEndpoint(v string) Option { return func(b *settingsBuilder) { b.meshEndpoint = &v } }

// WithHeartbeatTTLSecs 设置心跳 TTL 秒（默认 30）。
func WithHeartbeatTTLSecs(v uint64) Option {
	return func(b *settingsBuilder) { b.heartbeatTTLSecs = &v }
}

// WithHeartbeatIntervalSecs 显式设置心跳间隔秒（默认 ttl/3）。
func WithHeartbeatIntervalSecs(v uint64) Option {
	return func(b *settingsBuilder) { b.heartbeatIntervalSecs = &v }
}

// WithRequestTimeoutMs 设置常规请求超时毫秒（默认 5000）。
func WithRequestTimeoutMs(v uint64) Option {
	return func(b *settingsBuilder) { b.requestTimeoutMs = &v }
}

// WithWatchTimeoutSecs 设置 watch 长轮询超时秒（默认 30；∈[1,300]）。
func WithWatchTimeoutSecs(v uint64) Option {
	return func(b *settingsBuilder) { b.watchTimeoutSecs = &v }
}

// WithWatchRequestMarginMs 设置 watch HTTP 超时余量毫秒（默认 5000）。
func WithWatchRequestMarginMs(v uint64) Option {
	return func(b *settingsBuilder) { b.watchRequestMarginMs = &v }
}

// WithRetryRead 设置读操作重试策略（默认 5 次 full jitter）。
func WithRetryRead(v RetryPolicy) Option { return func(b *settingsBuilder) { b.retryRead = &v } }

// WithRetryWrite 设置写操作重试策略（默认 1 次，快速失败）。
func WithRetryWrite(v RetryPolicy) Option { return func(b *settingsBuilder) { b.retryWrite = &v } }

// WithRetryMesh 设置 mesh 调用重试策略（默认 1 次）。
func WithRetryMesh(v RetryPolicy) Option { return func(b *settingsBuilder) { b.retryMesh = &v } }

// WithSnapshotCache 设置快照缓存。
func WithSnapshotCache(v SnapshotCacheSetting) Option {
	return func(b *settingsBuilder) { b.snapshotCache = &v }
}

// WithConfigPollIntervalMs 设置配置轮询默认间隔毫秒（默认 30000）。
func WithConfigPollIntervalMs(v uint64) Option {
	return func(b *settingsBuilder) { b.configPollIntervalMs = &v }
}

// WithDefaultHeader 追加一条默认 header（按序生效）。
func WithDefaultHeader(name, value string) Option {
	return func(b *settingsBuilder) {
		b.defaultHeaders = append(b.defaultHeaders, Header{Name: name, Value: value})
	}
}

// NewSettings 构建并全量校验设置（语义规格 §1.1 校验列；非法参数返回 KindInvalidParameter）。
func NewSettings(opts ...Option) (Settings, error) {
	b := &settingsBuilder{}
	for _, opt := range opts {
		opt(b)
	}
	registryEndpoint, err := resolveEndpoint("registry_endpoint", b.registryEndpoint,
		"VELOX_CLIENT__REGISTRY_ENDPOINT", "http://127.0.0.1:8300")
	if err != nil {
		return Settings{}, err
	}
	configEndpoint, err := resolveEndpoint("config_endpoint", b.configEndpoint,
		"VELOX_CLIENT__CONFIG_ENDPOINT", "http://127.0.0.1:8200")
	if err != nil {
		return Settings{}, err
	}
	meshEndpoint, err := resolveEndpoint("mesh_endpoint", b.meshEndpoint,
		"VELOX_CLIENT__MESH_ENDPOINT", "http://127.0.0.1:8100")
	if err != nil {
		return Settings{}, err
	}

	heartbeatTTLSecs := uint64(30)
	if b.heartbeatTTLSecs != nil {
		heartbeatTTLSecs = *b.heartbeatTTLSecs
	}
	if heartbeatTTLSecs < 1 {
		return Settings{}, invalidParam("heartbeat_ttl_secs", "must be >= 1")
	}
	var heartbeatIntervalSecs uint64
	if b.heartbeatIntervalSecs != nil {
		heartbeatIntervalSecs = *b.heartbeatIntervalSecs
		if heartbeatIntervalSecs < 1 || heartbeatIntervalSecs >= heartbeatTTLSecs {
			return Settings{}, invalidParam("heartbeat_interval_secs",
				fmt.Sprintf("must satisfy 1 <= x < heartbeat_ttl_secs(%d), got %d",
					heartbeatTTLSecs, heartbeatIntervalSecs))
		}
	} else {
		heartbeatIntervalSecs = heartbeatTTLSecs / 3
		if heartbeatIntervalSecs < 1 {
			heartbeatIntervalSecs = 1
		}
	}

	requestTimeoutMs := uint64(5000)
	if b.requestTimeoutMs != nil {
		requestTimeoutMs = *b.requestTimeoutMs
	}
	if requestTimeoutMs < 1 {
		return Settings{}, invalidParam("request_timeout_ms", "must be >= 1")
	}
	watchTimeoutSecs := uint64(30)
	if b.watchTimeoutSecs != nil {
		watchTimeoutSecs = *b.watchTimeoutSecs
	}
	if watchTimeoutSecs < 1 || watchTimeoutSecs > 300 {
		return Settings{}, invalidParam("watch_timeout_secs",
			fmt.Sprintf("must satisfy 1 <= x <= 300, got %d", watchTimeoutSecs))
	}
	watchRequestMarginMs := uint64(5000)
	if b.watchRequestMarginMs != nil {
		watchRequestMarginMs = *b.watchRequestMarginMs
	}

	retryRead := ReadDefault()
	if b.retryRead != nil {
		retryRead = *b.retryRead
	}
	retryWrite := WriteDefault()
	if b.retryWrite != nil {
		retryWrite = *b.retryWrite
	}
	retryMesh := MeshDefault()
	if b.retryMesh != nil {
		retryMesh = *b.retryMesh
	}
	for _, entry := range []struct {
		name   string
		policy RetryPolicy
	}{
		{"retry_read", retryRead},
		{"retry_write", retryWrite},
		{"retry_mesh", retryMesh},
	} {
		if entry.policy.MaxAttempts < 1 {
			return Settings{}, invalidParam(entry.name, "max_attempts must be >= 1")
		}
	}

	snapshotCache := SnapshotCacheSetting{}
	if b.snapshotCache != nil {
		snapshotCache = *b.snapshotCache
	}
	// 注：Go 侧 RefreshIntervalSecs 以 0 表示「未启用后台刷新」（Rust 为 Option.None），无 <1 非法态。

	configPollIntervalMs := uint64(30000)
	if b.configPollIntervalMs != nil {
		configPollIntervalMs = *b.configPollIntervalMs
	}
	if configPollIntervalMs == 0 {
		return Settings{}, invalidParam("config_poll_interval_ms", "must be > 0")
	}

	return Settings{
		RegistryEndpoint:      registryEndpoint,
		ConfigEndpoint:        configEndpoint,
		MeshEndpoint:          meshEndpoint,
		HeartbeatTTLSecs:      heartbeatTTLSecs,
		HeartbeatIntervalSecs: heartbeatIntervalSecs,
		RequestTimeoutMs:      requestTimeoutMs,
		WatchTimeoutSecs:      watchTimeoutSecs,
		WatchRequestMarginMs:  watchRequestMarginMs,
		RetryRead:             retryRead,
		RetryWrite:            retryWrite,
		RetryMesh:             retryMesh,
		SnapshotCache:         snapshotCache,
		ConfigPollIntervalMs:  configPollIntervalMs,
		DefaultHeaders:        b.defaultHeaders,
	}, nil
}

// resolveEndpoint 地址解析：构造参数 > 环境变量 > 默认值（语义规格 §1.2 冻结）。
func resolveEndpoint(name string, explicit *string, envKey, defaultVal string) (string, error) {
	raw := defaultVal
	if explicit != nil && *explicit != "" {
		raw = *explicit
	} else if v := os.Getenv(envKey); v != "" {
		raw = v
	}
	u, err := url.Parse(raw)
	if err != nil {
		return "", invalidParam(name, fmt.Sprintf("invalid URL '%s': %v", raw, err))
	}
	if (u.Scheme != "http" && u.Scheme != "https") || u.Host == "" {
		return "", invalidParam(name, fmt.Sprintf("must be absolute http(s) URL, got '%s'", raw))
	}
	return strings.TrimRight(raw, "/"), nil
}
