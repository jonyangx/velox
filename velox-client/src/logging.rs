//! 可观测性钩子（NFR-4）与日志红线（NFR-7）。
//!
//! 事件清单 E1–E8 冻结（语义规格 §7.2）；默认 no-op 实现，业务可选桥接 tracing/日志门面。
//! 日志红线（§7.3）：鉴权头与凭据值一律不记录——header 名可记，值脱敏为 `<redacted>`。

/// SDK 关键事件（E1–E8，语义规格 §7.2 冻结）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientEvent {
    /// E1 注册成功。
    RegisterOk,
    /// E2 注册失败（detail 含 code）。
    RegisterFailed,
    /// E3 心跳失败进入退避（detail 含连续失败次数；404 剔除终态亦记）。
    HeartbeatFailedBackoff,
    /// E4 只读降级命中快照。
    DegradedRead,
    /// E5 写操作快速失败。
    WriteFailFast,
    /// E6 控制面恢复续约成功。
    ResumedRenewal,
    /// E7 自动注销兜底触发（detail 含结果）。
    AutoDeregisterTriggered,
    /// E8 watch 断线重建。
    WatchReconnect,
}

impl ClientEvent {
    /// 事件稳定名称（E1–E8 对照）。
    pub fn as_str(&self) -> &'static str {
        match self {
            ClientEvent::RegisterOk => "E1_register_ok",
            ClientEvent::RegisterFailed => "E2_register_failed",
            ClientEvent::HeartbeatFailedBackoff => "E3_heartbeat_failed_backoff",
            ClientEvent::DegradedRead => "E4_degraded_read",
            ClientEvent::WriteFailFast => "E5_write_fail_fast",
            ClientEvent::ResumedRenewal => "E6_resumed_renewal",
            ClientEvent::AutoDeregisterTriggered => "E7_auto_deregister_triggered",
            ClientEvent::WatchReconnect => "E8_watch_reconnect",
        }
    }
}

/// 日志钩子扩展点：默认 no-op；不初始化全局 subscriber、不自行实现文件日志（章程硬性规范 7）。
pub trait ClientLogger: Send + Sync + 'static {
    /// 接收事件与脱敏后的详情。
    fn event(&self, event: ClientEvent, detail: &str);
}

/// 日志红线（NFR-7 冻结）：敏感 header（鉴权/会话凭据）值一律脱敏。
pub const SENSITIVE_HEADER_NAMES: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
];

/// 判断 header 名是否敏感（大小写不敏感）。
pub fn is_sensitive_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SENSITIVE_HEADER_NAMES.contains(&lower.as_str())
}

/// 脱敏 header 值为 `<redacted>`（header 名保留）。
pub fn redact_header_value(name: &str, value: &str) -> String {
    if is_sensitive_header(name) {
        "<redacted>".to_string()
    } else {
        value.to_string()
    }
}
