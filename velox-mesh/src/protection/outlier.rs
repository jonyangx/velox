//! 实例级异常摘除（Outlier Detection / 被动健康检查）。
//!
//! - 按 `(service, instance_id)` 跟踪连续失败数，达标后指数退避临时摘除；
//! - 受 `max_ejection_percent` Panic 阈值兜底，防止全实例摘除引发自我拒绝服务；
//! - 实例从 registry 快照离线后经 [`OutlierDetector::retain_instances`] 同步回收内存。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::config::OutlierDetectionConfig;
use crate::discovery::Endpoint;
use crate::protection::Clock;

/// 管理面单个被摘除实例视图（snake_case JSON）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct EjectedInstanceView {
    pub instance_id: Uuid,
    pub consecutive_failures: u32,
    pub ejection_count: u32,
    pub remaining_secs: u64,
}

#[derive(Debug, Default)]
struct OutlierEntry {
    consecutive_failures: u32,
    ejection_count: u32,
    ejected_until: Option<Instant>,
}

/// 单服务异常实例检测器。
pub struct OutlierDetector {
    service: String,
    consecutive_failures: u32,
    base_ejection_secs: u64,
    max_ejection_secs: u64,
    max_ejection_percent: u8,
    clock: Arc<dyn Clock>,
    entries: Mutex<HashMap<Uuid, OutlierEntry>>,
}

impl OutlierDetector {
    pub fn new(service: String, cfg: &OutlierDetectionConfig, clock: Arc<dyn Clock>) -> Self {
        Self {
            service,
            consecutive_failures: cfg.consecutive_failures,
            base_ejection_secs: cfg.base_ejection_secs,
            max_ejection_secs: cfg.max_ejection_secs,
            max_ejection_percent: cfg.max_ejection_percent,
            clock,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// 对候选实例列表执行异常摘除过滤与 Panic 阈值兜底。
    pub fn filter_candidates(&self, endpoints: &[Endpoint]) -> Vec<Endpoint> {
        if endpoints.is_empty() {
            return Vec::new();
        }
        let now = self.clock.now();
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());

        let mut healthy = Vec::with_capacity(endpoints.len());
        let mut ejected: Vec<(Instant, Endpoint)> = Vec::new();

        for ep in endpoints {
            match g.get(&ep.instance_id).and_then(|e| e.ejected_until) {
                Some(until) if until > now => ejected.push((until, ep.clone())),
                _ => healthy.push(ep.clone()),
            }
        }
        drop(g);

        if ejected.is_empty() {
            return healthy;
        }

        let max_allowed = (endpoints.len() * self.max_ejection_percent as usize) / 100;
        if ejected.len() <= max_allowed && !healthy.is_empty() {
            return healthy;
        }

        // 触发 Panic 阈值兜底：至少保留 endpoints.len() - max_allowed（且至少 1 个）候选，
        // 按 ejected_until 从早到晚（最快到期优先）补足
        let min_keep = endpoints.len().saturating_sub(max_allowed).max(1);
        ejected.sort_by_key(|(until, _)| *until);
        for (_, ep) in ejected {
            if healthy.len() >= min_keep {
                break;
            }
            healthy.push(ep);
        }
        tracing::warn!(
            service = %self.service,
            total = endpoints.len(),
            kept = healthy.len(),
            max_ejection_percent = self.max_ejection_percent,
            "outlier panic threshold triggered, falling back to earliest-expiring instances"
        );
        healthy
    }

    /// 记录实例一次成功调用：清零连续失败；若曾处于摘除态（到期探活成功），重置退避计数。
    pub fn record_success(&self, instance_id: Uuid) {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = g.get_mut(&instance_id) else {
            return;
        };
        entry.consecutive_failures = 0;
        if entry.ejected_until.is_some() {
            entry.ejected_until = None;
            entry.ejection_count = 0;
            drop(g);
            tracing::info!(
                service = %self.service,
                instance_id = %instance_id,
                "outlier instance recovered after probe"
            );
        }
    }

    /// 记录实例一次失败调用（连接失败 / 超时 / 502..=504）：连续达标即摘除。
    pub fn record_failure(&self, instance_id: Uuid) {
        let now = self.clock.now();
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = g.entry(instance_id).or_default();
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        if entry.consecutive_failures >= self.consecutive_failures {
            entry.consecutive_failures = 0;
            entry.ejection_count = entry.ejection_count.saturating_add(1);
            let shift = (entry.ejection_count - 1).min(20);
            let duration_secs = self
                .base_ejection_secs
                .saturating_mul(1u64 << shift)
                .min(self.max_ejection_secs);
            entry.ejected_until = Some(now + Duration::from_secs(duration_secs));
            let ejection_count = entry.ejection_count;
            drop(g);
            tracing::warn!(
                service = %self.service,
                instance_id = %instance_id,
                ejection_count = ejection_count,
                ejection_secs = duration_secs,
                "outlier instance ejected"
            );
        }
    }

    /// 快照更新联动：清理已不在快照中的离线实例状态，防内存泄漏。
    pub fn retain_instances(&self, active: &HashSet<Uuid>) {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|id, _| active.contains(id));
    }

    /// 人工复位：清空全部摘除与失败记录，返回清除的活跃摘除实例数。
    pub fn reset(&self) -> usize {
        let now = self.clock.now();
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let active_ejected = g
            .values()
            .filter(|e| e.ejected_until.is_some_and(|t| t > now))
            .count();
        g.clear();
        active_ejected
    }

    /// 管理面当前处于摘除期的实例列表（按 instance_id 排序稳定输出）。
    pub fn ejected_views(&self) -> Vec<EjectedInstanceView> {
        let now = self.clock.now();
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<EjectedInstanceView> = g
            .iter()
            .filter_map(|(&instance_id, entry)| {
                let until = entry.ejected_until?;
                if until <= now {
                    return None;
                }
                Some(EjectedInstanceView {
                    instance_id,
                    consecutive_failures: entry.consecutive_failures,
                    ejection_count: entry.ejection_count,
                    remaining_secs: until.saturating_duration_since(now).as_secs().max(1),
                })
            })
            .collect();
        out.sort_by_key(|v| v.instance_id);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protection::MockClock;

    fn ep(port: u16) -> Endpoint {
        Endpoint {
            instance_id: Uuid::new_v4(),
            address: "127.0.0.1".to_string(),
            port,
        }
    }

    #[test]
    fn exponential_backoff_ejection_and_recovery() {
        let clock = Arc::new(MockClock::new());
        let detector = OutlierDetector::new(
            "svc".to_string(),
            &OutlierDetectionConfig {
                enabled: true,
                consecutive_failures: 2,
                base_ejection_secs: 10,
                max_ejection_secs: 35,
                max_ejection_percent: 50,
            },
            clock.clone(),
        );
        let a = ep(9001);
        let b = ep(9002);
        let all = vec![a.clone(), b.clone()];

        // 第 1 次摘除：10s
        detector.record_failure(a.instance_id);
        detector.record_failure(a.instance_id);
        assert_eq!(detector.filter_candidates(&all).len(), 1);
        assert_eq!(detector.ejected_views()[0].remaining_secs, 10);

        // 10s 后到期，再连败 2 次 → 第 2 次摘除：20s
        clock.advance(Duration::from_secs(10));
        assert_eq!(detector.filter_candidates(&all).len(), 2);
        detector.record_failure(a.instance_id);
        detector.record_failure(a.instance_id);
        assert_eq!(detector.ejected_views()[0].remaining_secs, 20);

        // 20s 后到期，再连败 2 次 → 第 3 次摘除受 max=35 封顶
        clock.advance(Duration::from_secs(20));
        detector.record_failure(a.instance_id);
        detector.record_failure(a.instance_id);
        assert_eq!(detector.ejected_views()[0].remaining_secs, 35);

        // 35s 后探活成功 → 归零退避计数
        clock.advance(Duration::from_secs(35));
        detector.record_success(a.instance_id);
        detector.record_failure(a.instance_id);
        detector.record_failure(a.instance_id);
        assert_eq!(detector.ejected_views()[0].remaining_secs, 10);
    }

    #[test]
    fn panic_threshold_prevents_total_ejection() {
        let clock = Arc::new(MockClock::new());
        let detector = OutlierDetector::new(
            "svc".to_string(),
            &OutlierDetectionConfig {
                enabled: true,
                consecutive_failures: 1,
                base_ejection_secs: 30,
                max_ejection_secs: 300,
                max_ejection_percent: 50,
            },
            clock.clone(),
        );
        let a = ep(9001);
        let b = ep(9002);
        let all = vec![a.clone(), b.clone()];

        // t=0 摘除 A（到期 t=30）
        detector.record_failure(a.instance_id);
        assert_eq!(
            detector.filter_candidates(&all)[0].instance_id,
            b.instance_id
        );

        // t=5 摘除 B（到期 t=35）→ 两台全摘，触发 Panic 兜底，放出最快到期的 A
        clock.advance(Duration::from_secs(5));
        detector.record_failure(b.instance_id);
        let kept = detector.filter_candidates(&all);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].instance_id, a.instance_id);
    }

    #[test]
    fn retain_instances_clears_offline_entries() {
        let clock = Arc::new(MockClock::new());
        let detector = OutlierDetector::new(
            "svc".to_string(),
            &OutlierDetectionConfig {
                enabled: true,
                consecutive_failures: 1,
                base_ejection_secs: 30,
                max_ejection_secs: 300,
                max_ejection_percent: 50,
            },
            clock,
        );
        let a = ep(9001);
        let b = ep(9002);
        detector.record_failure(a.instance_id);
        assert_eq!(detector.ejected_views().len(), 1);

        // 快照更新仅保留 B
        detector.retain_instances(&HashSet::from([b.instance_id]));
        assert!(detector.ejected_views().is_empty());
    }
}
