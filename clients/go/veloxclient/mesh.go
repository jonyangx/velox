package veloxclient

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
)

// MeshRequest mesh 调用请求（path 不含 /proxy 前缀，如 "greeting"）。
type MeshRequest struct {
	// Service 目标服务名。
	Service string
	// Method HTTP 方法（如 http.MethodGet）。
	Method string
	// Path 相对路径（可空 = 仅 /proxy/{service}）。
	Path string
	// Headers 显式请求头。
	Headers http.Header
	// Body 请求体（可空）。
	Body []byte
}

// NewMeshGet 便捷构造（GET，无 body）。
func NewMeshGet(service, path string) MeshRequest {
	return MeshRequest{Service: service, Method: http.MethodGet, Path: path, Headers: http.Header{}}
}

// NewMeshPostJSON 便捷构造（POST + JSON body，自动带 content-type: application/json）。
func NewMeshPostJSON(service, path string, body interface{}) (MeshRequest, error) {
	enc, err := json.Marshal(body)
	if err != nil {
		return MeshRequest{}, invalidParam("request_body", err.Error())
	}
	headers := http.Header{}
	headers.Set("Content-Type", "application/json")
	return MeshRequest{Service: service, Method: http.MethodPost, Path: path, Headers: headers, Body: enc}, nil
}

// MeshResponse mesh 调用响应（透传上游）。
type MeshResponse struct {
	// Status 上游 HTTP 状态码。
	Status int
	// Headers 上游响应头。
	Headers http.Header
	// Body 上游响应体。
	Body []byte
}

// JSON 按 JSON 解析上游响应体（2xx 语义；失败归 KindUnknownResponse 不崩溃）。
func (r *MeshResponse) JSON(out interface{}) error {
	dec := json.NewDecoder(bytes.NewReader(r.Body))
	if err := dec.Decode(out); err != nil {
		return unknownResponse(r.Status, fmt.Sprintf("invalid JSON response: %v", err))
	}
	return nil
}

// Text 响应体文本。
func (r *MeshResponse) Text() string { return string(r.Body) }

// MeshURL URL 拼装（纯函数可测）：{mesh}/proxy/{service} +（path 非空时）/{path}。
func MeshURL(endpoint, service, path string) string {
	url := trimRightSlash(endpoint) + "/proxy/" + service
	if path != "" {
		if path[0] != '/' {
			url += "/"
		}
		url += path
	}
	return url
}

func trimRightSlash(s string) string {
	for len(s) > 0 && s[len(s)-1] == '/' {
		s = s[:len(s)-1]
	}
	return s
}

// Invoke mesh 数据面便捷调用（服务名 → URL；默认 max_attempts=1 不自动重试；
// 非 2xx 按语义规格 §2.4 解析：velox 契约 → Api 含稳定 code，否则 UnknownResponse 保留状态码）。
func (c *Client) Invoke(ctx context.Context, req MeshRequest) (*MeshResponse, error) {
	if err := c.ensureOpen(); err != nil {
		return nil, err
	}
	if isBlank(req.Service) {
		return nil, invalidParam("service", "must not be empty")
	}
	if req.Method == "" {
		req.Method = http.MethodGet
	}
	url := MeshURL(c.settings.MeshEndpoint, req.Service, req.Path)
	resp := c.execute(ctx, req.Method, url, TargetMesh, "mesh_invoke", req.Headers, req.Body,
		c.settings.RetryMesh, 0)
	if resp.Err != nil {
		return nil, resp.Err
	}
	if !isSuccess(resp.Status) {
		return nil, normalizeError(resp.Status, resp.Body)
	}
	return &MeshResponse{Status: resp.Status, Headers: resp.Header, Body: resp.Body}, nil
}
