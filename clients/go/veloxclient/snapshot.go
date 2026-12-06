package veloxclient

import (
	"sync"
	"time"
)

// nowMs 当前毫秒时间戳（快照年龄计算；回拨风险由调用方 saturating 比较兜底）。
func nowMs() uint64 {
	return uint64(time.Now().UnixMilli())
}

// Snapshot 带降级标识的快照（AC-3③ / AC-9①；Degraded=true 表示命中陈旧缓存）。
type Snapshot[T any] struct {
	// Data 数据。
	Data T
	// Degraded 是否降级（命中陈旧缓存）。
	Degraded bool
	// FetchedAtMs 拉取时间（毫秒时间戳）。
	FetchedAtMs uint64
}

// cachedEntry 单条目缓存。
type cachedEntry[T any] struct {
	data        T
	fetchedAtMs uint64
}

func (e *cachedEntry[T]) ageMs(atMs uint64) uint64 {
	if atMs < e.fetchedAtMs {
		return 0 // 时钟回拨兜底（Rust saturating_sub 等价）
	}
	return atMs - e.fetchedAtMs
}

// snapshotCache 线程安全快照缓存（per service 键；无持久化——进程重启即重建）。
type snapshotCache[T any] struct {
	mu      sync.Mutex
	entries map[string]cachedEntry[T]
}

func newSnapshotCache[T any]() *snapshotCache[T] {
	return &snapshotCache[T]{entries: make(map[string]cachedEntry[T])}
}

func (c *snapshotCache[T]) get(key string) (cachedEntry[T], bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	e, ok := c.entries[key]
	return e, ok
}

func (c *snapshotCache[T]) put(key string, data T) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.entries[key] = cachedEntry[T]{data: data, fetchedAtMs: nowMs()}
}
