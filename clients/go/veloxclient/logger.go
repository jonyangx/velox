package veloxclient

import (
	"strings"
)

// ClientEvent SDK 关键事件（E1–E8，语义规格 §7.2 冻结）。
type ClientEvent int

const (
	// EventRegisterOk E1 注册成功。
	EventRegisterOk ClientEvent = iota
	// EventRegisterFailed E2 注册失败（detail 含 code）。
	EventRegisterFailed
	// EventHeartbeatFailedBackoff E3 心跳失败进入退避（detail 含连续失败次数；404 剔除终态亦记）。
	EventHeartbeatFailedBackoff
	// EventDegradedRead E4 只读降级命中快照。
	EventDegradedRead
	// EventWriteFailFast E5 写操作快速失败。
	EventWriteFailFast
	// EventResumedRenewal E6 控制面恢复续约成功。
	EventResumedRenewal
	// EventAutoDeregisterTriggered E7 自动注销兜底触发（detail 含结果）。
	EventAutoDeregisterTriggered
	// EventWatchReconnect E8 watch 断线重建。
	EventWatchReconnect
)

// String 事件稳定名称（E1–E8 对照）。
func (e ClientEvent) String() string {
	switch e {
	case EventRegisterOk:
		return "E1_register_ok"
	case EventRegisterFailed:
		return "E2_register_failed"
	case EventHeartbeatFailedBackoff:
		return "E3_heartbeat_failed_backoff"
	case EventDegradedRead:
		return "E4_degraded_read"
	case EventWriteFailFast:
		return "E5_write_fail_fast"
	case EventResumedRenewal:
		return "E6_resumed_renewal"
	case EventAutoDeregisterTriggered:
		return "E7_auto_deregister_triggered"
	case EventWatchReconnect:
		return "E8_watch_reconnect"
	default:
		return "unknown_event"
	}
}

// ClientLogger 日志钩子扩展点：默认 no-op；SDK 不强制日志框架（语义规格 §7.2）。
type ClientLogger interface {
	// Event 接收事件与脱敏后的详情。
	Event(event ClientEvent, detail string)
}

// ClientLoggerFunc 函数适配器（惯用形态）。
type ClientLoggerFunc func(event ClientEvent, detail string)

// Event 实现 ClientLogger。
func (f ClientLoggerFunc) Event(event ClientEvent, detail string) { f(event, detail) }

// noopLogger 默认 no-op 实现。
type noopLogger struct{}

func (noopLogger) Event(ClientEvent, string) {}

// sensitiveHeaderNames 日志红线（NFR-7 冻结）：鉴权/会话凭据类 header 名（小写）。
var sensitiveHeaderNames = []string{
	"authorization",
	"proxy-authorization",
	"cookie",
	"set-cookie",
	"x-api-key",
	"x-auth-token",
}

// IsSensitiveHeader 判断 header 名是否敏感（大小写不敏感）。
func IsSensitiveHeader(name string) bool {
	lower := strings.ToLower(name)
	for _, n := range sensitiveHeaderNames {
		if lower == n {
			return true
		}
	}
	return false
}

// RedactHeaderValue 脱敏 header 值为 <redacted>（header 名保留；语义规格 §7.3）。
func RedactHeaderValue(name, value string) string {
	if IsSensitiveHeader(name) {
		return "<redacted>"
	}
	return value
}
