//! Prometheus Exposition Format 0.0.4 轻量化指标引擎（ADR 0009）。
//!
//! 特点：
//! - 零新增外部依赖，纯标准库原子计数 + 可实例化 [`MetricsRegistry`]（并行测试天然隔离）；
//! - 支持 Counter / Gauge / Histogram 与动态 Collector 回调（抓取瞬间按需读取权威状态）；
//! - 内置 [`status_class`] 低基数归类，遵守低基数标签红线（NFR-2）。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// 标准 Prometheus 0.0.4 文本内容类型。
pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// 默认 HTTP 请求耗时直方图桶上界（秒）。
pub const DEFAULT_HTTP_BUCKETS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// HTTP 状态码低基数归类（防高基数标签膨胀）。
pub fn status_class(code: u16) -> &'static str {
    match code {
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        500..=599 => "5xx",
        _ => "other",
    }
}

type LabelKey = Vec<(&'static str, String)>;
type CollectorFn = Box<dyn Fn(&mut DynamicMetrics) + Send + Sync + 'static>;

fn to_label_key(labels: &[(&'static str, &str)]) -> LabelKey {
    labels.iter().map(|(k, v)| (*k, (*v).to_string())).collect()
}

struct CounterFamily {
    help: &'static str,
    series: BTreeMap<LabelKey, Arc<AtomicU64>>,
}

struct GaugeFamily {
    help: &'static str,
    series: BTreeMap<LabelKey, Arc<AtomicI64>>,
}

struct HistogramEntry {
    buckets: Vec<AtomicU64>,
    count: AtomicU64,
    sum_nanos: AtomicU64,
}

impl HistogramEntry {
    fn new(bucket_len: usize) -> Self {
        let mut buckets = Vec::with_capacity(bucket_len);
        for _ in 0..bucket_len {
            buckets.push(AtomicU64::new(0));
        }
        Self {
            buckets,
            count: AtomicU64::new(0),
            sum_nanos: AtomicU64::new(0),
        }
    }

    fn observe(&self, bounds: &[f64], value_secs: f64) {
        let v = if value_secs.is_finite() && value_secs >= 0.0 {
            value_secs
        } else {
            0.0
        };
        for (idx, &bound) in bounds.iter().enumerate() {
            if v <= bound {
                self.buckets[idx].fetch_add(1, Ordering::Relaxed);
            }
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        let nanos = (v * 1_000_000_000.0) as u64;
        self.sum_nanos.fetch_add(nanos, Ordering::Relaxed);
    }
}

struct HistogramFamily {
    help: &'static str,
    bounds: &'static [f64],
    series: BTreeMap<LabelKey, Arc<HistogramEntry>>,
}

/// 动态 Collector 收集缓冲（在 `/metrics` 抓取瞬间由各子系统权威状态填充）。
#[derive(Default)]
pub struct DynamicMetrics {
    counters: BTreeMap<&'static str, (&'static str, BTreeMap<LabelKey, u64>)>,
    gauges: BTreeMap<&'static str, (&'static str, BTreeMap<LabelKey, i64>)>,
}

impl DynamicMetrics {
    /// 记录一条动态 Counter 样本（同一抓取周期内按标签覆盖最新累计值）。
    pub fn counter(
        &mut self,
        name: &'static str,
        help: &'static str,
        labels: &[(&'static str, &str)],
        value: u64,
    ) {
        let entry = self
            .counters
            .entry(name)
            .or_insert_with(|| (help, BTreeMap::new()));
        entry.1.insert(to_label_key(labels), value);
    }

    /// 记录一条动态 Gauge 样本。
    pub fn gauge(
        &mut self,
        name: &'static str,
        help: &'static str,
        labels: &[(&'static str, &str)],
        value: i64,
    ) {
        let entry = self
            .gauges
            .entry(name)
            .or_insert_with(|| (help, BTreeMap::new()));
        entry.1.insert(to_label_key(labels), value);
    }
}

/// 可实例化的 Prometheus 指标注册表。
#[derive(Default)]
pub struct MetricsRegistry {
    counters: RwLock<BTreeMap<&'static str, CounterFamily>>,
    gauges: RwLock<BTreeMap<&'static str, GaugeFamily>>,
    histograms: RwLock<BTreeMap<&'static str, HistogramFamily>>,
    collectors: RwLock<Vec<CollectorFn>>,
}

impl MetricsRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 递增指定 Counter。
    pub fn inc_counter(
        &self,
        name: &'static str,
        help: &'static str,
        labels: &[(&'static str, &str)],
        delta: u64,
    ) {
        let key = to_label_key(labels);
        {
            let r = self.counters.read().unwrap_or_else(|e| e.into_inner());
            if let Some(atom) = r.get(name).and_then(|f| f.series.get(&key)) {
                atom.fetch_add(delta, Ordering::Relaxed);
                return;
            }
        }
        let mut w = self.counters.write().unwrap_or_else(|e| e.into_inner());
        let family = w.entry(name).or_insert_with(|| CounterFamily {
            help,
            series: BTreeMap::new(),
        });
        let atom = family
            .series
            .entry(key)
            .or_insert_with(|| Arc::new(AtomicU64::new(0)));
        atom.fetch_add(delta, Ordering::Relaxed);
    }

    /// 设置指定 Gauge 的当前值。
    pub fn set_gauge(
        &self,
        name: &'static str,
        help: &'static str,
        labels: &[(&'static str, &str)],
        value: i64,
    ) {
        let key = to_label_key(labels);
        {
            let r = self.gauges.read().unwrap_or_else(|e| e.into_inner());
            if let Some(atom) = r.get(name).and_then(|f| f.series.get(&key)) {
                atom.store(value, Ordering::Relaxed);
                return;
            }
        }
        let mut w = self.gauges.write().unwrap_or_else(|e| e.into_inner());
        let family = w.entry(name).or_insert_with(|| GaugeFamily {
            help,
            series: BTreeMap::new(),
        });
        let atom = family
            .series
            .entry(key)
            .or_insert_with(|| Arc::new(AtomicI64::new(0)));
        atom.store(value, Ordering::Relaxed);
    }

    /// 增减指定 Gauge（返回更新前的值）。
    pub fn add_gauge(
        &self,
        name: &'static str,
        help: &'static str,
        labels: &[(&'static str, &str)],
        delta: i64,
    ) {
        let key = to_label_key(labels);
        {
            let r = self.gauges.read().unwrap_or_else(|e| e.into_inner());
            if let Some(atom) = r.get(name).and_then(|f| f.series.get(&key)) {
                atom.fetch_add(delta, Ordering::Relaxed);
                return;
            }
        }
        let mut w = self.gauges.write().unwrap_or_else(|e| e.into_inner());
        let family = w.entry(name).or_insert_with(|| GaugeFamily {
            help,
            series: BTreeMap::new(),
        });
        let atom = family
            .series
            .entry(key)
            .or_insert_with(|| Arc::new(AtomicI64::new(0)));
        atom.fetch_add(delta, Ordering::Relaxed);
    }

    /// 向默认 HTTP 延迟桶 Histogram 写入一条观测值（秒）。
    pub fn observe_histogram(
        &self,
        name: &'static str,
        help: &'static str,
        labels: &[(&'static str, &str)],
        value_secs: f64,
    ) {
        self.observe_histogram_with_buckets(name, help, DEFAULT_HTTP_BUCKETS, labels, value_secs);
    }

    /// 向自定义桶 Histogram 写入一条观测值（秒）。
    pub fn observe_histogram_with_buckets(
        &self,
        name: &'static str,
        help: &'static str,
        bounds: &'static [f64],
        labels: &[(&'static str, &str)],
        value_secs: f64,
    ) {
        let key = to_label_key(labels);
        {
            let r = self.histograms.read().unwrap_or_else(|e| e.into_inner());
            if let Some(family) = r.get(name) {
                if let Some(entry) = family.series.get(&key) {
                    entry.observe(family.bounds, value_secs);
                    return;
                }
            }
        }
        let mut w = self.histograms.write().unwrap_or_else(|e| e.into_inner());
        let family = w.entry(name).or_insert_with(|| HistogramFamily {
            help,
            bounds,
            series: BTreeMap::new(),
        });
        let entry = family
            .series
            .entry(key)
            .or_insert_with(|| Arc::new(HistogramEntry::new(family.bounds.len())));
        entry.observe(family.bounds, value_secs);
    }

    /// 注册动态抓取回调（仅在 `/metrics` 被请求时执行）。
    pub fn register_collector<F>(&self, collector: F)
    where
        F: Fn(&mut DynamicMetrics) + Send + Sync + 'static,
    {
        self.collectors
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(collector));
    }

    /// 渲染符合 Prometheus Exposition Format 0.0.4 的文本快照。
    pub fn render_prometheus(&self) -> String {
        let mut out = String::with_capacity(2048);

        // 1. 静态 Counter
        {
            let r = self.counters.read().unwrap_or_else(|e| e.into_inner());
            for (name, family) in r.iter() {
                let _ = writeln!(out, "# HELP {name} {}", family.help);
                let _ = writeln!(out, "# TYPE {name} counter");
                for (labels, atom) in &family.series {
                    write_sample(&mut out, name, labels, atom.load(Ordering::Relaxed));
                }
            }
        }

        // 2. 静态 Gauge
        {
            let r = self.gauges.read().unwrap_or_else(|e| e.into_inner());
            for (name, family) in r.iter() {
                let _ = writeln!(out, "# HELP {name} {}", family.help);
                let _ = writeln!(out, "# TYPE {name} gauge");
                for (labels, atom) in &family.series {
                    write_sample(&mut out, name, labels, atom.load(Ordering::Relaxed));
                }
            }
        }

        // 3. Histogram
        {
            let r = self.histograms.read().unwrap_or_else(|e| e.into_inner());
            for (name, family) in r.iter() {
                let _ = writeln!(out, "# HELP {name} {}", family.help);
                let _ = writeln!(out, "# TYPE {name} histogram");
                for (labels, entry) in &family.series {
                    for (idx, &bound) in family.bounds.iter().enumerate() {
                        let c = entry.buckets[idx].load(Ordering::Relaxed);
                        write_bucket_sample(&mut out, name, labels, &format_f64(bound), c);
                    }
                    let total_count = entry.count.load(Ordering::Relaxed);
                    write_bucket_sample(&mut out, name, labels, "+Inf", total_count);
                    let sum_secs = entry.sum_nanos.load(Ordering::Relaxed) as f64 / 1_000_000_000.0;
                    write_suffixed_sample(&mut out, name, "_sum", labels, format_f64(sum_secs));
                    write_suffixed_sample(&mut out, name, "_count", labels, total_count);
                }
            }
        }

        // 4. 动态 Collector（在独立缓冲聚合，不持有其他锁）
        let mut dyn_metrics = DynamicMetrics::default();
        {
            let collectors = self.collectors.read().unwrap_or_else(|e| e.into_inner());
            for collector in collectors.iter() {
                collector(&mut dyn_metrics);
            }
        }
        for (name, (help, series)) in &dyn_metrics.counters {
            let _ = writeln!(out, "# HELP {name} {help}");
            let _ = writeln!(out, "# TYPE {name} counter");
            for (labels, val) in series {
                write_sample(&mut out, name, labels, val);
            }
        }
        for (name, (help, series)) in &dyn_metrics.gauges {
            let _ = writeln!(out, "# HELP {name} {help}");
            let _ = writeln!(out, "# TYPE {name} gauge");
            for (labels, val) in series {
                write_sample(&mut out, name, labels, val);
            }
        }

        out
    }

    /// 构造标准 Prometheus HTTP 200 响应（启用 `http-obs` 特性时可用）。
    #[cfg(feature = "http-obs")]
    pub fn http_response(&self) -> axum::response::Response {
        use axum::http::{header, HeaderValue, StatusCode};
        use axum::response::IntoResponse;

        let body = self.render_prometheus();
        (
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static(PROMETHEUS_CONTENT_TYPE),
            )],
            body,
        )
            .into_response()
    }
}

fn format_f64(v: f64) -> String {
    if v == 0.0 {
        "0".to_string()
    } else {
        format!("{v}")
    }
}

fn write_escaped_label_value(out: &mut String, val: &str) {
    for ch in val.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
}

fn write_labels(out: &mut String, labels: &LabelKey, extra: Option<(&str, &str)>) {
    if labels.is_empty() && extra.is_none() {
        return;
    }
    out.push('{');
    let mut first = true;
    for (k, v) in labels {
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(k);
        out.push_str("=\"");
        write_escaped_label_value(out, v);
        out.push('"');
    }
    if let Some((k, v)) = extra {
        if !first {
            out.push(',');
        }
        out.push_str(k);
        out.push_str("=\"");
        write_escaped_label_value(out, v);
        out.push('"');
    }
    out.push('}');
}

fn write_sample<V: std::fmt::Display>(out: &mut String, name: &str, labels: &LabelKey, val: V) {
    out.push_str(name);
    write_labels(out, labels, None);
    let _ = writeln!(out, " {val}");
}

fn write_suffixed_sample<V: std::fmt::Display>(
    out: &mut String,
    name: &str,
    suffix: &str,
    labels: &LabelKey,
    val: V,
) {
    out.push_str(name);
    out.push_str(suffix);
    write_labels(out, labels, None);
    let _ = writeln!(out, " {val}");
}

fn write_bucket_sample(out: &mut String, name: &str, labels: &LabelKey, le: &str, count: u64) {
    out.push_str(name);
    out.push_str("_bucket");
    write_labels(out, labels, Some(("le", le)));
    let _ = writeln!(out, " {count}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_class_covers_all_http_ranges() {
        assert_eq!(status_class(200), "2xx");
        assert_eq!(status_class(204), "2xx");
        assert_eq!(status_class(302), "3xx");
        assert_eq!(status_class(404), "4xx");
        assert_eq!(status_class(429), "4xx");
        assert_eq!(status_class(503), "5xx");
        assert_eq!(status_class(101), "other");
    }

    #[test]
    fn renders_counter_gauge_histogram_and_escapes_labels() {
        let reg = MetricsRegistry::new();
        reg.inc_counter(
            "velox_test_requests_total",
            "Total requests",
            &[("service", "svc-\"a\"\\1\nx"), ("status_class", "2xx")],
            3,
        );
        reg.set_gauge("velox_test_inflight", "Inflight", &[("service", "svc")], 5);
        reg.add_gauge("velox_test_inflight", "Inflight", &[("service", "svc")], -2);
        reg.observe_histogram_with_buckets(
            "velox_test_duration_seconds",
            "Duration",
            &[0.1, 0.5],
            &[("service", "svc")],
            0.05,
        );
        reg.observe_histogram_with_buckets(
            "velox_test_duration_seconds",
            "Duration",
            &[0.1, 0.5],
            &[("service", "svc")],
            0.8,
        );
        reg.register_collector(|m| {
            m.gauge("velox_test_dynamic_state", "Dynamic gauge", &[], 1);
            m.counter(
                "velox_test_dynamic_total",
                "Dynamic counter",
                &[("kind", "ok")],
                42,
            );
        });

        let text = reg.render_prometheus();
        assert!(text.contains("# HELP velox_test_requests_total Total requests"));
        assert!(text.contains("# TYPE velox_test_requests_total counter"));
        assert!(
            text.contains(
                r#"velox_test_requests_total{service="svc-\"a\"\\1\nx",status_class="2xx"} 3"#
            ),
            "escaped label missing:\n{text}"
        );
        assert!(text.contains(r#"velox_test_inflight{service="svc"} 3"#));
        assert!(text.contains(r#"velox_test_duration_seconds_bucket{service="svc",le="0.1"} 1"#));
        assert!(text.contains(r#"velox_test_duration_seconds_bucket{service="svc",le="0.5"} 1"#));
        assert!(text.contains(r#"velox_test_duration_seconds_bucket{service="svc",le="+Inf"} 2"#));
        assert!(text.contains(r#"velox_test_duration_seconds_count{service="svc"} 2"#));
        assert!(text.contains("velox_test_dynamic_state 1"));
        assert!(text.contains(r#"velox_test_dynamic_total{kind="ok"} 42"#));
    }
}
