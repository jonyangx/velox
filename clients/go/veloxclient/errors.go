// Package veloxclient 是 velox 多语言客户端 SDK 的 Go 实现（参考实现：Rust velox-client crate）。
//
// 封装 velox 三件套既有 /api/v1/ HTTP+JSON 业务接入面（服务端零改造）：
// 注册生命周期（内置心跳 TTL/3、退避、优雅注销）、服务发现（可选快照缓存降级）、
// watch 长轮询订阅、配置读取与轮询、mesh 服务名便捷调用、统一错误契约与 header 注入点。
//
// SDK 是进程内库：无进程、无端口、无新部署单元（拓扑零变化）。
// 跨语言语义规格（冻结口径）见 velox-mono/docs/specs/003-velox-client/semantic-spec.md。
package veloxclient

import (
	"context"
	"fmt"
	"net"
	"syscall"
)

// TransportKind 传输层故障类别（语义规格 §2.1）。
type TransportKind int

const (
	// TransportConnectionRefused 连接被拒绝（目标端口无监听）。
	TransportConnectionRefused TransportKind = iota
	// TransportTimeout 请求超时。
	TransportTimeout
	// TransportDNSFailure DNS 解析失败。
	TransportDNSFailure
	// TransportOther 其他传输层错误（如响应体读取中断）。
	TransportOther
)

func (k TransportKind) String() string {
	switch k {
	case TransportConnectionRefused:
		return "connection refused"
	case TransportTimeout:
		return "timeout"
	case TransportDNSFailure:
		return "dns failure"
	default:
		return "transport error"
	}
}

// ErrorKind SDK 统一错误类别（六类，语义规格 §2.1）。
type ErrorKind int

const (
	// KindApi 服务端契约错误：Code 透传服务端稳定标识。
	KindApi ErrorKind = iota
	// KindUnknownResponse 非 JSON 响应或缺失 code 字段（保留 HTTP 状态码，不崩溃）。
	KindUnknownResponse
	// KindTransport 传输层故障（连接拒绝 / 超时 / DNS）。
	KindTransport
	// KindInvalidParameter 构造期/调用期参数校验失败。
	KindInvalidParameter
	// KindNoSnapshot 启用缓存但快照为空时的降级读。
	KindNoSnapshot
	// KindClosed 客户端已 Close 后再调用。
	KindClosed
)

func (k ErrorKind) String() string {
	switch k {
	case KindApi:
		return "api"
	case KindUnknownResponse:
		return "unknown_response"
	case KindTransport:
		return "transport"
	case KindInvalidParameter:
		return "invalid_parameter"
	case KindNoSnapshot:
		return "no_snapshot"
	case KindClosed:
		return "closed"
	default:
		return "unknown"
	}
}

// VeloxError SDK 统一错误（语义规格 §2.1）。
//
// 字段按 Kind 有效：KindApi 填 Code/Message/Status；KindUnknownResponse 填 Status/Detail；
// KindTransport 填 Transport/Endpoint；KindInvalidParameter 填 ParamName/Reason；
// KindNoSnapshot 填 Endpoint；KindClosed 无附加字段。
type VeloxError struct {
	Kind      ErrorKind
	Code      string        // 稳定错误码（仅 KindApi 非空，如 instance_not_found）
	Message   string        // 服务端原始消息（不本地化；仅 KindApi）
	Status    int           // HTTP 状态码（KindApi / KindUnknownResponse；0 = 无）
	Detail    string        // 诊断摘要（KindUnknownResponse，不含凭据）
	Transport TransportKind // 故障类别（KindTransport）
	Endpoint  string        // 目标端点（KindTransport / KindNoSnapshot）
	ParamName string        // 参数名（KindInvalidParameter）
	Reason    string        // 失败原因（KindInvalidParameter）
}

func (e *VeloxError) Error() string {
	switch e.Kind {
	case KindApi:
		return fmt.Sprintf("api error: code=%s, status=%d, message=%s", e.Code, e.Status, e.Message)
	case KindUnknownResponse:
		return fmt.Sprintf("unknown response: status=%d, detail=%s", e.Status, e.Detail)
	case KindTransport:
		return fmt.Sprintf("transport: %s -> %s", e.Transport, e.Endpoint)
	case KindInvalidParameter:
		return fmt.Sprintf("invalid parameter: %s: %s", e.ParamName, e.Reason)
	case KindNoSnapshot:
		return fmt.Sprintf("no snapshot: %s", e.Endpoint)
	case KindClosed:
		return "client closed"
	default:
		return "velox error"
	}
}

// IsRetryable 冻结的可重试分类（语义规格 §2.2）：Transport + 5xx + 429 可重试，其余不可。
func (e *VeloxError) IsRetryable() bool {
	switch e.Kind {
	case KindTransport:
		return true
	case KindApi:
		return e.Status >= 500 || e.Code == "too_many_requests"
	default:
		return false
	}
}

// IsDegraded 恒为 false：降级成功不是错误，降级经 Snapshot.Degraded 表达（语义规格 §2.1）。
func (e *VeloxError) IsDegraded() bool { return false }

func apiError(code, message string, status int) *VeloxError {
	return &VeloxError{Kind: KindApi, Code: code, Message: message, Status: status}
}

func unknownResponse(status int, detail string) *VeloxError {
	return &VeloxError{Kind: KindUnknownResponse, Status: status, Detail: detail}
}

func transportError(kind TransportKind, endpoint string) *VeloxError {
	return &VeloxError{Kind: KindTransport, Transport: kind, Endpoint: endpoint}
}

func invalidParam(name, reason string) *VeloxError {
	return &VeloxError{Kind: KindInvalidParameter, ParamName: name, Reason: reason}
}

func noSnapshotError(endpoint string) *VeloxError {
	return &VeloxError{Kind: KindNoSnapshot, Endpoint: endpoint}
}

// ErrClosed 客户端已 Close 后再调用的统一错误值。
var ErrClosed = &VeloxError{Kind: KindClosed}

// ClassifyTransport 将 Go 传输层错误映射为 TransportKind（公开供诊断与测试对齐口径）。
func ClassifyTransport(err error) TransportKind { return classifyTransportError(err) }

// classifyTransportError 将 Go 传输层错误映射为 TransportKind（语义规格 §2.1）。
func classifyTransportError(err error) TransportKind {
	if err == nil {
		return TransportOther
	}
	if ve, ok := err.(*VeloxError); ok && ve.Kind == KindTransport {
		return ve.Transport
	}
	if netErr, ok := err.(net.Error); ok && netErr.Timeout() {
		return TransportTimeout
	}
	// 超时亦可能以 context.DeadlineExceeded 形态出现（http.Client 内部 deadline）。
	if err == context.DeadlineExceeded {
		return TransportTimeout
	}
	var dnsErr *net.DNSError
	if asErr(err, &dnsErr) {
		return TransportDNSFailure
	}
	if err == syscall.ECONNREFUSED || isConnectionRefused(err) {
		return TransportConnectionRefused
	}
	return TransportOther
}

// asErr 为兼容 go1.22 的 errors.As 薄封装（不引入额外依赖）。
func asErr(err error, target **net.DNSError) bool {
	for err != nil {
		if e, ok := err.(*net.DNSError); ok {
			*target = e
			return true
		}
		u, ok := err.(interface{ Unwrap() error })
		if !ok {
			return false
		}
		err = u.Unwrap()
	}
	return false
}

func isConnectionRefused(err error) bool {
	for err != nil {
		if err == syscall.ECONNREFUSED {
			return true
		}
		u, ok := err.(interface{ Unwrap() error })
		if !ok {
			return false
		}
		err = u.Unwrap()
	}
	return false
}
