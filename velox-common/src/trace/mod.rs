//! W3C `traceparent` 与 `X-Request-Id` 分布式追踪上下文组件（ADR 0009）。
//!
//! 职责：
//! - 严格解析/校验入站 W3C `traceparent`（`00-<32hex>-<16hex>-<2hex>`），非法或缺失时自动重生；
//! - 为每次入站请求生成独立 `span_id`，支持派生同 `trace_id` 的下游子级 `traceparent`；
//! - 启用 `http-obs` 特性时提供 axum 中间件 [`trace_middleware`]：
//!   将 [`TraceContext`] 写入请求 Extensions、以结构化 `tracing::info_span!` 包裹请求并回写响应头。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// W3C Trace Context 标准请求头名（小写）。
pub const TRACEPARENT_HEADER: &str = "traceparent";
/// 请求关联标识头名（小写）。
pub const REQUEST_ID_HEADER: &str = "x-request-id";

/// 解析或生成的单次请求追踪上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContext {
    /// 32 位小写十六进制（128-bit，非全零）
    pub trace_id: String,
    /// 本服务当前请求 span 的 16 位小写十六进制（64-bit，非全零）
    pub span_id: String,
    /// W3C trace-flags（低位 0x01 表示 sampled）
    pub flags: u8,
    /// 面向日志与排查的请求 ID（优先沿用合法入站 `x-request-id`，否则等于 `trace_id`）
    pub request_id: String,
}

impl TraceContext {
    /// 从原始头值解析（不依赖 axum，便于纯库与单测调用）。
    pub fn from_raw_headers(traceparent: Option<&str>, request_id: Option<&str>) -> Self {
        let (trace_id, flags) = traceparent
            .and_then(parse_traceparent)
            .map(|(tid, _parent, f)| (tid, f))
            .unwrap_or_else(|| (generate_trace_id(), 0x01));
        let span_id = generate_span_id();
        let request_id = request_id
            .map(str::trim)
            .filter(|v| is_valid_request_id(v))
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| trace_id.clone());
        Self {
            trace_id,
            span_id,
            flags,
            request_id,
        }
    }

    /// 本请求对应的 `traceparent` 头值（用于回写响应头）。
    pub fn traceparent_value(&self) -> String {
        format!("00-{}-{}-{:02x}", self.trace_id, self.span_id, self.flags)
    }

    /// 为下游出站调用派生子级 `traceparent`（保持同一 `trace_id`，生成新 `span_id`）。
    pub fn child_traceparent(&self) -> String {
        let child_span = generate_span_id();
        format!("00-{}-{}-{:02x}", self.trace_id, child_span, self.flags)
    }

    /// 从 axum `HeaderMap` 解析或生成上下文（启用 `http-obs` 特性时可用）。
    #[cfg(feature = "http-obs")]
    pub fn from_headers(headers: &axum::http::HeaderMap) -> Self {
        let tp = headers
            .get(TRACEPARENT_HEADER)
            .and_then(|v| v.to_str().ok());
        let rid = headers.get(REQUEST_ID_HEADER).and_then(|v| v.to_str().ok());
        Self::from_raw_headers(tp, rid)
    }
}

/// 严格校验并解析 W3C `traceparent`（仅支持 version `00`）。
///
/// 返回 `Some((trace_id, parent_id, flags))`；全零 ID、长度不符或含非十六进制字符返回 `None`。
pub fn parse_traceparent(raw: &str) -> Option<(String, String, u8)> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split('-');
    let version = parts.next()?;
    let trace_id = parts.next()?;
    let parent_id = parts.next()?;
    let flags_hex = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if version != "00" || trace_id.len() != 32 || parent_id.len() != 16 || flags_hex.len() != 2 {
        return None;
    }
    if !is_lower_hex_non_zero(trace_id) || !is_lower_hex_non_zero(parent_id) {
        return None;
    }
    if !flags_hex
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let flags = u8::from_str_radix(flags_hex, 16).ok()?;
    Some((trace_id.to_string(), parent_id.to_string(), flags))
}

fn is_lower_hex_non_zero(s: &str) -> bool {
    let mut has_non_zero = false;
    for b in s.bytes() {
        match b {
            b'0' => {}
            b'1'..=b'9' | b'a'..=b'f' => has_non_zero = true,
            _ => return false,
        }
    }
    has_non_zero
}

fn is_valid_request_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
}

static FALLBACK_SEQ: AtomicU64 = AtomicU64::new(1);

fn random_16_bytes() -> [u8; 16] {
    #[cfg(any(feature = "http-obs", feature = "test-support"))]
    {
        *uuid::Uuid::new_v4().as_bytes()
    }
    #[cfg(not(any(feature = "http-obs", feature = "test-support")))]
    {
        // 无 uuid 特性时的纯标准库熵兜底（时间戳 + 原子计数 + splitmix64 混淆）
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let seq = FALLBACK_SEQ.fetch_add(1, Ordering::Relaxed);
        let a = splitmix64(nanos ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let b = splitmix64(a ^ (seq.rotate_left(17)));
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&a.to_le_bytes());
        bytes[8..].copy_from_slice(&b.to_le_bytes());
        bytes
    }
}

#[cfg(not(any(feature = "http-obs", feature = "test-support")))]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// 生成 32 位小写十六进制非全零 `trace_id`。
pub fn generate_trace_id() -> String {
    let mut bytes = random_16_bytes();
    if bytes.iter().all(|&b| b == 0) {
        bytes[15] = 1;
    }
    encode_hex(&bytes)
}

/// 生成 16 位小写十六进制非全零 `span_id`。
pub fn generate_span_id() -> String {
    let bytes = random_16_bytes();
    let mut half = [0u8; 8];
    half.copy_from_slice(&bytes[..8]);
    if half.iter().all(|&b| b == 0) {
        half[7] = 1;
    }
    encode_hex(&half)
}

/// axum 中间件：解析/生成 [`TraceContext`]，挂入请求扩展，建立带 `trace_id` 的 span，并写回响应头。
#[cfg(feature = "http-obs")]
pub async fn trace_middleware(
    service_name: &'static str,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{HeaderName, HeaderValue};
    use tracing::Instrument;

    let ctx = TraceContext::from_headers(req.headers());
    let method = req.method().clone();
    req.extensions_mut().insert(ctx.clone());

    let span = tracing::info_span!(
        "http_request",
        service = service_name,
        trace_id = %ctx.trace_id,
        span_id = %ctx.span_id,
        request_id = %ctx.request_id,
        method = %method,
    );

    let mut resp = next.run(req).instrument(span).await;

    if let Ok(val) = HeaderValue::from_str(&ctx.traceparent_value()) {
        resp.headers_mut()
            .insert(HeaderName::from_static(TRACEPARENT_HEADER), val);
    }
    if let Ok(val) = HeaderValue::from_str(&ctx.request_id) {
        resp.headers_mut()
            .insert(HeaderName::from_static(REQUEST_ID_HEADER), val);
    }
    resp
}

// 避免开启 feature 时未用警告
#[allow(dead_code)]
fn _touch_fallback_imports() {
    let _ = (
        &FALLBACK_SEQ,
        SystemTime::UNIX_EPOCH,
        UNIX_EPOCH,
        Ordering::Relaxed,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_traceparent_preserves_trace_id_and_rotates_span_id() {
        let incoming = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let ctx = TraceContext::from_raw_headers(Some(incoming), Some("req-abc-123"));
        assert_eq!(ctx.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(ctx.span_id.len(), 16);
        assert_ne!(ctx.span_id, "00f067aa0ba902b7");
        assert_eq!(ctx.flags, 1);
        assert_eq!(ctx.request_id, "req-abc-123");

        let child = ctx.child_traceparent();
        let (ctid, cspan, cflags) = parse_traceparent(&child).expect("child must be valid");
        assert_eq!(ctid, ctx.trace_id);
        assert_ne!(cspan, ctx.span_id);
        assert_eq!(cflags, 1);
    }

    #[test]
    fn invalid_or_missing_traceparent_generates_fresh_valid_context() {
        for bad in [
            None,
            Some(""),
            Some("invalid"),
            Some("01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"),
            Some("00-00000000000000000000000000000000-00f067aa0ba902b7-01"),
            Some("00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01"),
            Some("00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01"),
        ] {
            let ctx = TraceContext::from_raw_headers(bad, None);
            let parsed = parse_traceparent(&ctx.traceparent_value());
            assert!(
                parsed.is_some(),
                "bad={bad:?} should generate valid traceparent"
            );
            assert_eq!(ctx.request_id, ctx.trace_id);
        }
    }
}
