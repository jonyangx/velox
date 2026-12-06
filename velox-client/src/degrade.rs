//! 降级语义（FR-9/AC-9；语义规格 §8）：缓存快照只读降级 + 写快速失败 + 恢复续约。
//!
//! SDK 不引入新的一致性域：降级口径是 mesh 既有语义的客户端复刻。

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// 当前毫秒时间戳（快照年龄计算；进程内时钟源一致，回拨风险由 saturating_sub 兜底）。
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 带降级标识的快照（AC-3③ / AC-9①；`degraded=true` 表示命中陈旧缓存）。
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot<T> {
    /// 数据。
    pub data: T,
    /// 是否降级（命中陈旧缓存）。
    pub degraded: bool,
    /// 拉取时间（毫秒时间戳）。
    pub fetched_at_ms: u64,
}

/// 单条目缓存（per 查询键）。
#[derive(Debug, Clone)]
pub(crate) struct CachedEntry<T> {
    pub(crate) data: T,
    pub(crate) fetched_at_ms: u64,
}

impl<T: Clone> CachedEntry<T> {
    /// 以当前时间构造缓存条目。
    pub(crate) fn new(data: T) -> Self {
        Self {
            data,
            fetched_at_ms: now_ms(),
        }
    }

    /// 距拉取时刻的毫秒年龄。
    pub(crate) fn age_ms(&self, at_ms: u64) -> u64 {
        at_ms.saturating_sub(self.fetched_at_ms)
    }
}

/// 线程安全快照缓存（per service 键；无持久化——进程重启即重建）。
#[derive(Debug, Default)]
pub(crate) struct SnapshotCache<T> {
    entries: Mutex<std::collections::HashMap<String, CachedEntry<T>>>,
}

impl<T: Clone> SnapshotCache<T> {
    /// 读取缓存条目（clone）。
    pub(crate) fn get(&self, key: &str) -> Option<CachedEntry<T>> {
        self.entries.lock().ok()?.get(key).cloned()
    }

    /// 写入/更新缓存条目。
    pub(crate) fn put(&self, key: String, data: T) {
        if let Ok(mut map) = self.entries.lock() {
            map.insert(key, CachedEntry::new(data));
        }
    }
}
