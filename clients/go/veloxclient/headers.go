package veloxclient

import (
	"net/http"
)

// InjectTarget 出站请求目标分类（覆盖三类调用面；语义规格 §7.1）。
type InjectTarget int

const (
	// TargetRegistry velox-registry（注册/心跳/注销/发现/watch）。
	TargetRegistry InjectTarget = iota
	// TargetConfig velox-config（配置读取）。
	TargetConfig
	// TargetMesh velox-mesh 数据面（/proxy）。
	TargetMesh
)

// String 目标名称（日志/诊断用）。
func (t InjectTarget) String() string {
	switch t {
	case TargetRegistry:
		return "registry"
	case TargetConfig:
		return "config"
	case TargetMesh:
		return "mesh"
	default:
		return "unknown"
	}
}

// InjectContext 注入上下文：target + 操作标识（如 register / heartbeat / get_config）。
type InjectContext struct {
	Target    InjectTarget
	Operation string
}

// HeaderInjector header 注入器扩展点：作用于全部出站请求；默认不注入任何头（AC-8③）。
// 业务可注入 Trace 上下文 / 鉴权头（本需求不实现具体方案，FR-8）。
type HeaderInjector interface {
	// Inject 在出站请求 header 上注入内容（headers 已含 SDK 默认头与调用方显式头）。
	Inject(ctx *InjectContext, headers http.Header)
}

// HeaderInjectorFunc 函数适配器（惯用形态）。
type HeaderInjectorFunc func(ctx *InjectContext, headers http.Header)

// Inject 实现 HeaderInjector。
func (f HeaderInjectorFunc) Inject(ctx *InjectContext, headers http.Header) { f(ctx, headers) }
