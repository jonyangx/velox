//! UT：设置校验全表 / 地址优先级 / 退避序列 / 错误分类 / watch 纯函数 / 日志红线（零网络依赖）。

use std::time::Duration;

use velox_client::configcenter::poll::validate_poll_interval_ms;
use velox_client::error::{TransportKind, VeloxError};
use velox_client::logging::{is_sensitive_header, redact_header_value};
use velox_client::mesh::mesh_url;
use velox_client::registry::watch::{clamp_watch_timeout, should_notify};
use velox_client::retry::{apply_full_jitter, exponential_delay_ms, RetryPolicy};
use velox_client::settings::{ClientSettings, SnapshotCacheSetting};

// ---------- 设置校验全表（§1.1 每行校验规则各一例） ----------

#[test]
fn settings_defaults_are_valid() {
    let s = ClientSettings::builder().build().unwrap();
    assert_eq!(s.registry_endpoint, "http://127.0.0.1:8300");
    assert_eq!(s.config_endpoint, "http://127.0.0.1:8200");
    assert_eq!(s.mesh_endpoint, "http://127.0.0.1:8100");
    assert_eq!(s.heartbeat_ttl_secs, 30);
    // 心跳间隔默认 ttl/3（AC-2⑤）。
    assert_eq!(s.heartbeat_interval_secs, 10);
    assert_eq!(s.request_timeout_ms, 5000);
    assert_eq!(s.watch_timeout_secs, 30);
    assert_eq!(s.watch_request_margin_ms, 5000);
    assert_eq!(s.retry_read.max_attempts, 5);
    assert_eq!(s.retry_write.max_attempts, 1);
    assert_eq!(s.retry_mesh.max_attempts, 1);
    assert_eq!(s.snapshot_cache, SnapshotCacheSetting::Disabled);
    assert_eq!(s.config_poll_interval_ms, 30000);
}

#[test]
fn settings_rejects_invalid_urls() {
    let err = ClientSettings::builder()
        .registry_endpoint("not-a-url")
        .build()
        .unwrap_err();
    assert!(
        matches!(err, VeloxError::InvalidParameter { name, .. } if name == "registry_endpoint")
    );
    let err = ClientSettings::builder()
        .mesh_endpoint("ftp://nope")
        .build()
        .unwrap_err();
    assert!(matches!(err, VeloxError::InvalidParameter { name, .. } if name == "mesh_endpoint"));
}

#[test]
fn settings_rejects_bad_heartbeat_params() {
    let err = ClientSettings::builder()
        .heartbeat_ttl_secs(0)
        .build()
        .unwrap_err();
    assert!(
        matches!(err, VeloxError::InvalidParameter { name, .. } if name == "heartbeat_ttl_secs")
    );
    // 1 <= interval < ttl（语义规格 §1.1）。
    let err = ClientSettings::builder()
        .heartbeat_ttl_secs(6)
        .heartbeat_interval_secs(6)
        .build()
        .unwrap_err();
    assert!(
        matches!(err, VeloxError::InvalidParameter { name, .. } if name == "heartbeat_interval_secs")
    );
    let err = ClientSettings::builder()
        .heartbeat_ttl_secs(6)
        .heartbeat_interval_secs(0)
        .build()
        .unwrap_err();
    assert!(
        matches!(err, VeloxError::InvalidParameter { name, .. } if name == "heartbeat_interval_secs")
    );
}

#[test]
fn settings_rejects_bad_timeouts_and_poll_interval() {
    let err = ClientSettings::builder()
        .request_timeout_ms(0)
        .build()
        .unwrap_err();
    assert!(
        matches!(err, VeloxError::InvalidParameter { name, .. } if name == "request_timeout_ms")
    );
    let err = ClientSettings::builder()
        .watch_timeout_secs(301)
        .build()
        .unwrap_err();
    assert!(
        matches!(err, VeloxError::InvalidParameter { name, .. } if name == "watch_timeout_secs")
    );
    let err = ClientSettings::builder()
        .watch_timeout_secs(0)
        .build()
        .unwrap_err();
    assert!(
        matches!(err, VeloxError::InvalidParameter { name, .. } if name == "watch_timeout_secs")
    );
    let err = ClientSettings::builder()
        .config_poll_interval_ms(0)
        .build()
        .unwrap_err();
    assert!(
        matches!(err, VeloxError::InvalidParameter { name, .. } if name == "config_poll_interval_ms")
    );
    assert!(validate_poll_interval_ms(0).is_err());
    assert!(validate_poll_interval_ms(1).is_ok());
}

#[test]
fn settings_rejects_bad_retry_and_cache() {
    let err = ClientSettings::builder()
        .retry_read(RetryPolicy {
            max_attempts: 0,
            base_delay_ms: 1,
            max_delay_ms: 1,
            jitter: false,
        })
        .build()
        .unwrap_err();
    assert!(matches!(err, VeloxError::InvalidParameter { name, .. } if name == "retry_read"));
    let err = ClientSettings::builder()
        .snapshot_cache(SnapshotCacheSetting::Enabled {
            refresh_interval_secs: Some(0),
            max_staleness_secs: 30,
        })
        .build()
        .unwrap_err();
    assert!(
        matches!(err, VeloxError::InvalidParameter { name, .. } if name == "snapshot_cache.refresh_interval_secs")
    );
}

#[test]
fn settings_ttl_div3_computed_when_unset() {
    let s = ClientSettings::builder()
        .heartbeat_ttl_secs(6)
        .build()
        .unwrap();
    assert_eq!(s.heartbeat_interval_secs, 2); // 6/3，demo 短 TTL 场景合法
    let s = ClientSettings::builder()
        .heartbeat_ttl_secs(2)
        .build()
        .unwrap();
    assert_eq!(s.heartbeat_interval_secs, 1); // 下限 1
}

// ---------- 地址优先级（构造参数 > 环境变量 > 默认，TC-17③） ----------

#[test]
fn settings_address_resolution_priority() {
    let tmp = std::env::temp_dir().join(format!("velox-client-env-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    // env 覆盖默认值：临时切换 env（串行进程内不与本文件其他断言冲突——其余用例显式传参）。
    std::env::set_var("VELOX_CLIENT__REGISTRY_ENDPOINT", "http://127.0.0.1:18300");
    let s = ClientSettings::builder().build().unwrap();
    assert_eq!(s.registry_endpoint, "http://127.0.0.1:18300");
    // 构造参数 > env。
    let s = ClientSettings::builder()
        .registry_endpoint("http://127.0.0.1:28300")
        .build()
        .unwrap();
    assert_eq!(s.registry_endpoint, "http://127.0.0.1:28300");
    std::env::remove_var("VELOX_CLIENT__REGISTRY_ENDPOINT");
    let s = ClientSettings::builder().build().unwrap();
    assert_eq!(s.registry_endpoint, "http://127.0.0.1:8300");
    let _ = std::fs::remove_dir_all(&tmp);
}

// ---------- 退避序列（jitter=off 精确断言 / on 断言界，语义规格 §2.3） ----------

#[test]
fn backoff_sequence_jitter_off_exact() {
    assert_eq!(exponential_delay_ms(500, 8000, 1), 500);
    assert_eq!(exponential_delay_ms(500, 8000, 2), 1000);
    assert_eq!(exponential_delay_ms(500, 8000, 3), 2000);
    assert_eq!(exponential_delay_ms(500, 8000, 4), 4000);
    assert_eq!(exponential_delay_ms(500, 8000, 5), 8000);
    assert_eq!(exponential_delay_ms(500, 8000, 6), 8000); // min(max, …)
    assert_eq!(exponential_delay_ms(500, 8000, 100), 8000); // 移位溢出钳制
}

#[test]
fn full_jitter_bounds() {
    assert_eq!(apply_full_jitter(0, 0.5), 0);
    // [delay/2, delay] 均匀。
    assert_eq!(apply_full_jitter(1000, 0.0), 500);
    assert_eq!(apply_full_jitter(1000, 1.0), 1000);
    assert_eq!(apply_full_jitter(1000, 0.5), 750);
    assert_eq!(apply_full_jitter(501, 0.0), 251); // ceil(501/2)
}

#[test]
fn policy_delay_respects_jitter_mode() {
    let off = RetryPolicy {
        max_attempts: 5,
        base_delay_ms: 500,
        max_delay_ms: 8000,
        jitter: false,
    };
    assert_eq!(off.delay_ms(3), 2000);
    let on = RetryPolicy {
        max_attempts: 5,
        base_delay_ms: 500,
        max_delay_ms: 8000,
        jitter: true,
    };
    for a in 1..=6 {
        let d = on.delay_ms(a);
        let raw = exponential_delay_ms(500, 8000, a);
        assert!(
            d >= raw / 2 && d <= raw,
            "jitter out of bounds a={a} d={d} raw={raw}"
        );
    }
}

// ---------- 错误分类表驱动（§2.2 每行一例，TC-19 判据） ----------

fn make_err(idx: usize) -> VeloxError {
    match idx {
        0 => VeloxError::Transport {
            kind: TransportKind::ConnectionRefused,
            endpoint: "http://127.0.0.1:1".into(),
        },
        1 => VeloxError::Transport {
            kind: TransportKind::Timeout,
            endpoint: "http://127.0.0.1:1".into(),
        },
        2 => VeloxError::Transport {
            kind: TransportKind::DnsFailure,
            endpoint: "http://no-such-host".into(),
        },
        3 => VeloxError::Api {
            code: "persist_failed".into(),
            message: "io".into(),
            status: 500,
        },
        4 => VeloxError::Api {
            code: "storage_internal_error".into(),
            message: "io".into(),
            status: 500,
        },
        5 => VeloxError::Api {
            code: "too_many_requests".into(),
            message: "limit".into(),
            status: 429,
        },
        6 => VeloxError::Api {
            code: "instance_not_found".into(),
            message: "gone".into(),
            status: 404,
        },
        7 => VeloxError::Api {
            code: "service_not_found".into(),
            message: "gone".into(),
            status: 404,
        },
        8 => VeloxError::Api {
            code: "config_not_found".into(),
            message: "gone".into(),
            status: 404,
        },
        9 => VeloxError::Api {
            code: "invalid_namespace".into(),
            message: "bad ns".into(),
            status: 400,
        },
        10 => VeloxError::Api {
            code: "invalid_parameter".into(),
            message: "bad param".into(),
            status: 400,
        },
        11 => VeloxError::UnknownResponse {
            status: Some(502),
            detail: "html".into(),
        },
        12 => VeloxError::InvalidParameter {
            name: "x".into(),
            reason: "y".into(),
        },
        13 => VeloxError::NoSnapshot {
            endpoint: "http://127.0.0.1:8300".into(),
        },
        _ => VeloxError::Closed,
    }
}

#[test]
fn error_retryable_classification_table() {
    let retryable = [0usize, 1, 2, 3, 4, 5];
    for idx in 0..=14 {
        let err = make_err(idx);
        assert_eq!(
            err.is_retryable(),
            retryable.contains(&idx),
            "idx={idx} err={err:?}"
        );
    }
}

#[test]
fn error_code_only_on_api_variant() {
    assert_eq!(make_err(6).code(), Some("instance_not_found"));
    assert_eq!(make_err(0).code(), None);
    assert_eq!(make_err(11).code(), None);
    // is_degraded 恒 false：降级经 Snapshot.degraded 表达（§2.1）。
    for idx in 0..=14 {
        assert!(!make_err(idx).is_degraded());
    }
}

// ---------- watch 纯函数（钳制 / 游标回调判定，TC-09④） ----------

#[test]
fn watch_timeout_clamped_to_300() {
    assert_eq!(clamp_watch_timeout(1), 1);
    assert_eq!(clamp_watch_timeout(30), 30);
    assert_eq!(clamp_watch_timeout(300), 300);
    assert_eq!(clamp_watch_timeout(301), 300);
    assert_eq!(clamp_watch_timeout(999999), 300);
    assert_eq!(clamp_watch_timeout(0), 1);
}

#[test]
fn watch_notify_only_on_index_change() {
    assert!(should_notify(None, 1)); // 首轮快照回调
    assert!(!should_notify(Some(1), 1)); // 空转不回调
    assert!(should_notify(Some(1), 2)); // index 变化回调
}

// ---------- 日志红线（NFR-7） ----------

#[test]
fn sensitive_header_values_redacted() {
    assert!(is_sensitive_header("Authorization"));
    assert!(is_sensitive_header("cookie"));
    assert!(!is_sensitive_header("x-trace-id"));
    assert_eq!(
        redact_header_value("Authorization", "Bearer secret"),
        "<redacted>"
    );
    assert_eq!(redact_header_value("X-Trace-Id", "abc"), "abc");
}

// ---------- mesh URL 拼装（TC-16 地址口径） ----------

#[test]
fn mesh_url_assembly() {
    assert_eq!(
        mesh_url("http://127.0.0.1:8100", "demo-provider", "greeting"),
        "http://127.0.0.1:8100/proxy/demo-provider/greeting"
    );
    assert_eq!(
        mesh_url("http://127.0.0.1:8100", "demo-provider", ""),
        "http://127.0.0.1:8100/proxy/demo-provider"
    );
    assert_eq!(
        mesh_url("http://127.0.0.1:8100/", "demo-provider", "a/b"),
        "http://127.0.0.1:8100/proxy/demo-provider/a/b"
    );
}

// ---------- watch HTTP 超时口径（timeout + margin） ----------

#[test]
fn watch_http_timeout_composition() {
    let s = ClientSettings::builder()
        .watch_timeout_secs(3)
        .watch_request_margin_ms(500)
        .build()
        .unwrap();
    assert_eq!(s.watch_http_timeout_ms(), 3500);
    let _ = Duration::from_millis(s.watch_http_timeout_ms());
}
