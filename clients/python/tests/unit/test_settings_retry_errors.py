"""设置表 / 退避 / 错误分类 / 红线 / 纯函数 单测（语义规格 §1/§2 冻结口径）。"""
import pytest

from velox_client import (
    ClientEvent,
    ClientSettings,
    ErrorKind,
    RetryPolicy,
    TransportKind,
    VeloxError,
    apply_full_jitter,
    clamp_watch_timeout,
    deep_equal,
    delay_ms,
    exponential_delay_ms,
    is_sensitive_header,
    mesh_url,
    normalize_error,
    redact_header_value,
    should_notify,
)


def test_settings_defaults():
    s = ClientSettings.builder().build()
    assert s.registry_endpoint == "http://127.0.0.1:8300"
    assert s.config_endpoint == "http://127.0.0.1:8200"
    assert s.mesh_endpoint == "http://127.0.0.1:8100"
    assert s.heartbeat_ttl_secs == 30
    assert s.heartbeat_interval_secs == 10  # ttl/3（AC-2⑤）
    assert s.request_timeout_ms == 5000
    assert s.watch_timeout_secs == 30
    assert s.watch_request_margin_ms == 5000
    assert s.config_poll_interval_ms == 30000
    assert s.retry_read.max_attempts == 5
    assert s.retry_read.base_delay_ms == 500
    assert s.retry_read.max_delay_ms == 8000
    assert s.retry_read.jitter is True
    assert s.retry_write.max_attempts == 1
    assert s.retry_mesh.max_attempts == 1
    assert s.watch_http_timeout_ms() == 35000
    assert s.snapshot_cache.enabled is False


@pytest.mark.parametrize("ttl,want", [(30, 10), (6, 2), (3, 1), (2, 1), (1, 1)])
def test_settings_interval_defaults(ttl, want):
    s = ClientSettings.builder().heartbeat_ttl_secs(ttl).build()
    assert s.heartbeat_interval_secs == want, f"ttl={ttl}"


def test_settings_env_then_explicit_priority():
    env = {"VELOX_CLIENT__REGISTRY_ENDPOINT": "http://10.0.0.1:9000"}
    # env > 默认
    s = ClientSettings.builder(lambda k: env.get(k)).build()
    assert s.registry_endpoint == "http://10.0.0.1:9000"
    # 构造参数 > env（TC-17③）
    s2 = ClientSettings.builder(lambda k: env.get(k)).registry_endpoint("http://10.9.9.9:7000").build()
    assert s2.registry_endpoint == "http://10.9.9.9:7000"
    # 无 env 无参数 → 默认
    s3 = ClientSettings.builder(lambda k: None).build()
    assert s3.registry_endpoint == "http://127.0.0.1:8300"


def test_settings_trailing_slash_trimmed():
    s = ClientSettings.builder().mesh_endpoint("http://127.0.0.1:8100/").build()
    assert s.mesh_endpoint == "http://127.0.0.1:8100"


@pytest.mark.parametrize("opts", [
    {"heartbeat_ttl_secs": 0},
    {"heartbeat_ttl_secs": 6, "heartbeat_interval_secs": 6},
    {"heartbeat_ttl_secs": 6, "heartbeat_interval_secs": 0},
    {"request_timeout_ms": 0},
    {"watch_timeout_secs": 0},
    {"watch_timeout_secs": 301},
    {"config_poll_interval_ms": 0},
    {"registry_endpoint": "not-a-url"},
    {"config_endpoint": "ftp://x"},
    {"mesh_endpoint": "http://"},
    {"retry_read": RetryPolicy(0, 1, 1, False)},
])
def test_settings_invalid_params_rejected(opts):
    with pytest.raises(VeloxError) as exc:
        b = ClientSettings.builder()
        for key, value in opts.items():
            getattr(b, key)(value)
        b.build()
    assert exc.value.kind is ErrorKind.INVALID_PARAMETER


def test_exponential_delay_sequence():
    # delay_n = min(max, base × 2^(n-1))；jitter=off 精确断言（TC-19 口径）。
    p = RetryPolicy(8, 500, 8000, False)
    assert [delay_ms(p, a) for a in range(1, 9)] == [500, 1000, 2000, 4000, 8000, 8000, 8000, 8000]
    assert exponential_delay_ms(500, 8000, 0) == 500  # attempt < 1 钳为 1
    assert exponential_delay_ms(3, 8000, 3) == 12
    assert exponential_delay_ms(500, 700, 2) == 700  # min(max, …)


def test_full_jitter_bounds():
    assert apply_full_jitter(0, 0.5) == 0
    assert apply_full_jitter(500, 0) == 250  # 下界 [delay/2, delay]
    assert apply_full_jitter(500, 0.999) == 499
    for i in range(200):
        got = apply_full_jitter(8000, (i % 10) / 10)
        assert 4000 <= got <= 8000, got


def test_retryable_classification():
    cases = [
        (VeloxError.transport_error(TransportKind.TIMEOUT, "http://x"), True),
        (VeloxError.api("persist_failed", "boom", 500), True),
        (VeloxError.api("too_many_requests", "limited", 429), True),
        (VeloxError.api("instance_not_found", "gone", 404), False),
        (VeloxError.api("invalid_parameter", "bad", 400), False),
        (VeloxError.api("config_not_found", "missing", 404), False),
        (VeloxError.unknown_response(502, "html"), False),
        (VeloxError.invalid_parameter("ttl", "must be >= 1"), False),
        (VeloxError.no_snapshot("http://x"), False),
        (VeloxError.closed(), False),
    ]
    for err, want in cases:
        assert err.is_retryable() == want, err.describe()


def test_error_invariants():
    e = VeloxError.api("instance_not_found", "原始消息", 404)
    assert e.code == "instance_not_found"
    assert e.status == 404
    assert e.message == "原始消息"
    assert e.is_degraded() is False  # 降级经 Snapshot.degraded 表达
    assert VeloxError.closed().args[0] == "client closed"
    assert "api code=instance_not_found" in e.describe()


def test_log_redaction():
    # 日志红线（NFR-7）：敏感 header 值脱敏，普通值原样。
    assert redact_header_value("Authorization", "Bearer secret") == "<redacted>"
    assert redact_header_value("x-api-key", "k-123") == "<redacted>"
    assert redact_header_value("X-Trace-Id", "t-1") == "t-1"
    assert is_sensitive_header("SET-COOKIE")
    assert not is_sensitive_header("content-type")


def test_client_event_stable_names():
    assert ClientEvent.REGISTER_OK.value == "E1_register_ok"
    assert ClientEvent.REGISTER_FAILED.value == "E2_register_failed"
    assert ClientEvent.HEARTBEAT_FAILED_BACKOFF.value == "E3_heartbeat_failed_backoff"
    assert ClientEvent.DEGRADED_READ.value == "E4_degraded_read"
    assert ClientEvent.WRITE_FAIL_FAST.value == "E5_write_fail_fast"
    assert ClientEvent.RESUMED_RENEWAL.value == "E6_resumed_renewal"
    assert ClientEvent.AUTO_DEREGISTER_TRIGGERED.value == "E7_auto_deregister_triggered"
    assert ClientEvent.WATCH_RECONNECT.value == "E8_watch_reconnect"


def test_normalize_error():
    e = normalize_error(404, '{"code":"config_not_found","message":"missing"}')
    assert e.kind is ErrorKind.API and e.code == "config_not_found" and e.status == 404
    for body in ("<html>oops</html>", '{"message":"no code"}', "42", "null", ""):
        e2 = normalize_error(502, body)
        assert e2.kind is ErrorKind.UNKNOWN_RESPONSE and e2.status == 502


def test_clamp_watch_timeout():
    assert clamp_watch_timeout(0) == 1
    assert clamp_watch_timeout(1) == 1
    assert clamp_watch_timeout(30) == 30
    assert clamp_watch_timeout(301) == 300
    assert clamp_watch_timeout(10240) == 300


def test_should_notify():
    assert should_notify(False, 0, 7) is True
    assert should_notify(True, 7, 7) is False
    assert should_notify(True, 7, 8) is True


def test_mesh_url():
    assert mesh_url("http://127.0.0.1:8100", "svc", "") == "http://127.0.0.1:8100/proxy/svc"
    assert mesh_url("http://127.0.0.1:8100/", "svc", "") == "http://127.0.0.1:8100/proxy/svc"
    assert mesh_url("http://127.0.0.1:8100", "svc", "greeting") == \
        "http://127.0.0.1:8100/proxy/svc/greeting"
    assert mesh_url("http://127.0.0.1:8100", "svc", "/greeting") == \
        "http://127.0.0.1:8100/proxy/svc/greeting"
    assert mesh_url("http://127.0.0.1:8100", "svc", "echo/deep") == \
        "http://127.0.0.1:8100/proxy/svc/echo/deep"


def test_deep_equal():
    assert deep_equal({"a": 1, "b": 2}, {"b": 2, "a": 1}) is True
    assert deep_equal({"a": {"x": [1, 2]}}, {"a": {"x": [1, 2]}}) is True
    assert deep_equal({"a": 1}, {"a": 2}) is False
    assert deep_equal({"a": 1}, {"a": 1, "b": 2}) is False
    assert deep_equal([1, 2], [2, 1]) is False
