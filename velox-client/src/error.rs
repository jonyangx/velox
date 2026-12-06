//! 统一错误契约（FR-7/AC-7）：六类错误 + 稳定 code 透传 + 可重试分类。
//!
//! 语义规格见 `velox-mono/docs/specs/003-velox-client/semantic-spec.md` §2；
//! 分类函数口径冻结，单测逐类断言（jitter=off 供时序断言）。

use core::fmt;

/// 传输层故障类别（error.rs 的语义规格 §2.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    /// 连接被拒绝（目标端口无监听 / 连接建立失败）。
    ConnectionRefused,
    /// 请求超时。
    Timeout,
    /// DNS 解析失败。
    DnsFailure,
    /// 其他传输层错误（如响应体读取中断）。
    Other,
}

/// SDK 统一错误枚举（语义规格 §2.1；`thiserror` 派生 Display）。
#[derive(Debug, thiserror::Error)]
pub enum VeloxError {
    /// 服务端契约错误：`code` 透传服务端稳定标识，可编程分支。
    #[error("api error: code={code}, status={status}, message={message}")]
    Api {
        /// 服务端稳定错误码（如 `instance_not_found`）。
        code: String,
        /// 服务端原始消息（不本地化）。
        message: String,
        /// HTTP 状态码。
        status: u16,
    },
    /// 未知响应：非 JSON 或缺失 `code` 字段（保留 HTTP 状态码，不崩溃）。
    #[error("unknown response: status={status:?}, detail={detail}")]
    UnknownResponse {
        /// HTTP 状态码（网络层失败时为 None）。
        status: Option<u16>,
        /// 诊断摘要（不含凭据）。
        detail: String,
    },
    /// 传输层故障（连接拒绝 / 超时 / DNS）。
    #[error("transport: {kind:?} -> {endpoint}")]
    Transport {
        /// 故障类别。
        kind: TransportKind,
        /// 目标端点（脱敏后的地址）。
        endpoint: String,
    },
    /// 构造期/调用期参数校验失败。
    #[error("invalid parameter: {name}: {reason}")]
    InvalidParameter {
        /// 参数名。
        name: String,
        /// 失败原因。
        reason: String,
    },
    /// 启用缓存但快照为空时的降级读（明确错误而非空数据误用）。
    #[error("no snapshot: {endpoint}")]
    NoSnapshot {
        /// 端点地址。
        endpoint: String,
    },
    /// 客户端已 close 后再调用。
    #[error("client closed")]
    Closed,
}

impl VeloxError {
    /// 仅 `Api` 变体有稳定 `code`，其余返回 `None`（语义规格 §2.1）。
    pub fn code(&self) -> Option<&str> {
        match self {
            VeloxError::Api { code, .. } => Some(code),
            _ => None,
        }
    }

    /// 冻结的可重试分类（语义规格 §2.2）：Transport + 5xx + 429 可重试，其余不可。
    pub fn is_retryable(&self) -> bool {
        match self {
            VeloxError::Transport { .. } => true,
            VeloxError::Api { code, status, .. } => *status >= 500 || code == "too_many_requests",
            VeloxError::UnknownResponse { .. }
            | VeloxError::InvalidParameter { .. }
            | VeloxError::NoSnapshot { .. }
            | VeloxError::Closed => false,
        }
    }

    /// 降级成功不是错误；降级经 `Snapshot.degraded` 表达，此函数恒为 false（语义规格 §2.1）。
    pub fn is_degraded(&self) -> bool {
        false
    }

    /// 便捷构造：参数校验错误。
    pub(crate) fn invalid(name: impl Into<String>, reason: impl Into<String>) -> Self {
        VeloxError::InvalidParameter {
            name: name.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for TransportKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            TransportKind::ConnectionRefused => "connection refused",
            TransportKind::Timeout => "timeout",
            TransportKind::DnsFailure => "dns failure",
            TransportKind::Other => "transport error",
        };
        f.write_str(s)
    }
}

/// 从 `reqwest::Error` 映射传输层故障类别（语义规格 §2.1）。
pub(crate) fn classify_reqwest_error(err: &reqwest::Error) -> TransportKind {
    if err.is_timeout() {
        return TransportKind::Timeout;
    }
    if err.is_connect() {
        // 连接失败中区分 DNS：沿 source 链检查解析类关键字（reqwest/hyper 文案差异兜底）。
        let mut source = std::error::Error::source(err);
        while let Some(s) = source {
            let msg = s.to_string().to_ascii_lowercase();
            if msg.contains("dns")
                || msg.contains("name or service not known")
                || msg.contains("nodename nor servname")
            {
                return TransportKind::DnsFailure;
            }
            source = s.source();
        }
        return TransportKind::ConnectionRefused;
    }
    TransportKind::Other
}
