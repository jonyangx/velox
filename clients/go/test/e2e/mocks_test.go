// Package e2e 实现 Go SDK 子系统级隔离 E2E 测试套件（BRD-006：K1–K6）。
// 所有下游依赖（registry / config / mesh）均以本地 httptest.NewServer 严格按契约模拟，
// 零外部进程与网络依赖。
package e2e

import (
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// recordedRequest 记录 Mock Server 收到的单条请求快照。
type recordedRequest struct {
	Method  string
	Path    string
	Query   string
	Headers http.Header
	Body    []byte
}

// mockInstance 对齐 velox-registry InstanceView 契约（snake_case）。
type mockInstance struct {
	ID                    string            `json:"id"`
	Service               string            `json:"service"`
	Address               string            `json:"address"`
	Port                  uint16            `json:"port"`
	Metadata              map[string]string `json:"metadata"`
	SecondsSinceHeartbeat uint64            `json:"seconds_since_heartbeat"`
	Healthy               bool              `json:"healthy"`
}

// ============================================================================
// 1. MockRegistryServer
// ============================================================================

type mockRegistry struct {
	server *httptest.Server

	mu            sync.Mutex
	version       uint64
	seq           uint64
	services      map[string][]mockInstance
	unavailable   bool
	heartbeat404  bool
	persistFailed bool
	recorded      []recordedRequest
	requests      atomic.Int64
	notifyCh      chan struct{}
	closedCh      chan struct{}
}

func startMockRegistry() *mockRegistry {
	m := &mockRegistry{
		services: make(map[string][]mockInstance),
		notifyCh: make(chan struct{}),
		closedCh: make(chan struct{}),
	}
	m.server = httptest.NewServer(http.HandlerFunc(m.serveHTTP))
	return m
}

func (m *mockRegistry) URL() string { return m.server.URL }

func (m *mockRegistry) Close() {
	select {
	case <-m.closedCh:
	default:
		close(m.closedCh)
	}
	m.server.Close()
}

func (m *mockRegistry) broadcastLocked() {
	close(m.notifyCh)
	m.notifyCh = make(chan struct{})
}

func (m *mockRegistry) setServiceInstances(service string, list []mockInstance) uint64 {
	m.mu.Lock()
	defer m.mu.Unlock()
	if len(list) == 0 {
		delete(m.services, service)
	} else {
		cp := make([]mockInstance, len(list))
		copy(cp, list)
		m.services[service] = cp
	}
	m.version++
	v := m.version
	m.broadcastLocked()
	return v
}

func (m *mockRegistry) setUnavailable(v bool) {
	m.mu.Lock()
	m.unavailable = v
	m.mu.Unlock()
}

func (m *mockRegistry) setHeartbeat404(v bool) {
	m.mu.Lock()
	m.heartbeat404 = v
	m.mu.Unlock()
}

func (m *mockRegistry) setPersistFailed(v bool) {
	m.mu.Lock()
	m.persistFailed = v
	m.mu.Unlock()
}

func (m *mockRegistry) requestCount() int64 { return m.requests.Load() }

func (m *mockRegistry) recordedRequests() []recordedRequest {
	m.mu.Lock()
	defer m.mu.Unlock()
	out := make([]recordedRequest, len(m.recorded))
	copy(out, m.recorded)
	return out
}

func writeJSON(w http.ResponseWriter, status int, payload interface{}) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(payload)
}

func (m *mockRegistry) serveHTTP(w http.ResponseWriter, r *http.Request) {
	body, _ := io.ReadAll(r.Body)
	m.requests.Add(1)
	m.mu.Lock()
	m.recorded = append(m.recorded, recordedRequest{
		Method:  r.Method,
		Path:    r.URL.Path,
		Query:   r.URL.RawQuery,
		Headers: r.Header.Clone(),
		Body:    body,
	})
	unavailable := m.unavailable
	m.mu.Unlock()

	if unavailable {
		writeJSON(w, http.StatusServiceUnavailable, map[string]string{
			"code":    "service_unavailable",
			"message": "mock registry unavailable",
		})
		return
	}

	path := r.URL.Path
	switch {
	case path == "/healthz" && r.Method == http.MethodGet:
		writeJSON(w, http.StatusOK, map[string]string{"status": "ok", "service": "velox-registry"})
		return
	case path == "/api/v1/registry/services" && r.Method == http.MethodGet:
		m.mu.Lock()
		names := make([]string, 0, len(m.services))
		for k := range m.services {
			names = append(names, k)
		}
		sort.Strings(names)
		m.mu.Unlock()
		writeJSON(w, http.StatusOK, names)
		return
	case path == "/api/v1/registry/watch" && r.Method == http.MethodGet:
		m.handleWatch(w, r)
		return
	case strings.HasPrefix(path, "/api/v1/registry/services/"):
		m.handleServicePath(w, r, strings.TrimPrefix(path, "/api/v1/registry/services/"), body)
		return
	default:
		writeJSON(w, http.StatusNotFound, map[string]string{"code": "not_found", "message": "not found"})
	}
}

func (m *mockRegistry) handleServicePath(w http.ResponseWriter, r *http.Request, tail string, body []byte) {
	parts := strings.Split(tail, "/")
	// {name}/instances
	if len(parts) == 2 && parts[1] == "instances" {
		service := parts[0]
		if r.Method == http.MethodPost {
			var req struct {
				Address  string            `json:"address"`
				Port     uint16            `json:"port"`
				Metadata map[string]string `json:"metadata"`
			}
			if err := json.Unmarshal(body, &req); err != nil {
				writeJSON(w, http.StatusBadRequest, map[string]string{"code": "invalid_parameter", "message": err.Error()})
				return
			}
			m.mu.Lock()
			if m.persistFailed {
				m.mu.Unlock()
				writeJSON(w, http.StatusInternalServerError, map[string]string{
					"code":    "persist_failed",
					"message": "mock persist failure",
				})
				return
			}
			m.seq++
			md := req.Metadata
			if md == nil {
				md = map[string]string{}
			}
			inst := mockInstance{
				ID:                    fmt.Sprintf("inst-%d", m.seq),
				Service:               service,
				Address:               req.Address,
				Port:                  req.Port,
				Metadata:              md,
				SecondsSinceHeartbeat: 0,
				Healthy:               true,
			}
			m.services[service] = append(m.services[service], inst)
			m.version++
			m.broadcastLocked()
			m.mu.Unlock()
			writeJSON(w, http.StatusOK, inst)
			return
		}
		if r.Method == http.MethodGet {
			healthyOnly := r.URL.Query().Get("healthy") == "true"
			m.mu.Lock()
			list, ok := m.services[service]
			var out []mockInstance
			if ok {
				for _, item := range list {
					if !healthyOnly || item.Healthy {
						out = append(out, item)
					}
				}
			}
			m.mu.Unlock()
			if !ok {
				writeJSON(w, http.StatusNotFound, map[string]string{
					"code":    "service_not_found",
					"message": fmt.Sprintf("service '%s' not found", service),
				})
				return
			}
			if out == nil {
				out = []mockInstance{}
			}
			writeJSON(w, http.StatusOK, out)
			return
		}
	}
	// {name}/instances/{id}/heartbeat
	if len(parts) == 4 && parts[1] == "instances" && parts[3] == "heartbeat" && r.Method == http.MethodPut {
		service, id := parts[0], parts[2]
		m.mu.Lock()
		if m.heartbeat404 {
			m.mu.Unlock()
			writeJSON(w, http.StatusNotFound, map[string]string{
				"code":    "instance_not_found",
				"message": "mock heartbeat 404",
			})
			return
		}
		found := false
		for i := range m.services[service] {
			if m.services[service][i].ID == id {
				m.services[service][i].Healthy = true
				m.services[service][i].SecondsSinceHeartbeat = 0
				found = true
				break
			}
		}
		m.mu.Unlock()
		if !found {
			writeJSON(w, http.StatusNotFound, map[string]string{
				"code":    "instance_not_found",
				"message": fmt.Sprintf("instance '%s' not found", id),
			})
			return
		}
		writeJSON(w, http.StatusOK, map[string]bool{"ok": true})
		return
	}
	// {name}/instances/{id}
	if len(parts) == 3 && parts[1] == "instances" && r.Method == http.MethodDelete {
		service, id := parts[0], parts[2]
		m.mu.Lock()
		if m.persistFailed {
			m.mu.Unlock()
			writeJSON(w, http.StatusInternalServerError, map[string]string{
				"code":    "persist_failed",
				"message": "mock persist failure",
			})
			return
		}
		list, ok := m.services[service]
		if !ok {
			m.mu.Unlock()
			writeJSON(w, http.StatusNotFound, map[string]string{
				"code":    "service_not_found",
				"message": fmt.Sprintf("service '%s' not found", service),
			})
			return
		}
		kept := make([]mockInstance, 0, len(list))
		removed := false
		for _, item := range list {
			if item.ID == id {
				removed = true
			} else {
				kept = append(kept, item)
			}
		}
		if !removed {
			m.mu.Unlock()
			writeJSON(w, http.StatusNotFound, map[string]string{
				"code":    "instance_not_found",
				"message": fmt.Sprintf("instance '%s' not found", id),
			})
			return
		}
		if len(kept) == 0 {
			delete(m.services, service)
		} else {
			m.services[service] = kept
		}
		m.version++
		m.broadcastLocked()
		m.mu.Unlock()
		writeJSON(w, http.StatusOK, map[string]bool{"ok": true})
		return
	}
	writeJSON(w, http.StatusNotFound, map[string]string{"code": "not_found", "message": "not found"})
}

func (m *mockRegistry) snapshotLocked() (uint64, map[string][]mockInstance) {
	cp := make(map[string][]mockInstance, len(m.services))
	for k, v := range m.services {
		items := make([]mockInstance, len(v))
		copy(items, v)
		cp[k] = items
	}
	return m.version, cp
}

func (m *mockRegistry) handleWatch(w http.ResponseWriter, r *http.Request) {
	timeoutSecs := uint64(30)
	if raw := r.URL.Query().Get("timeout_secs"); raw != "" {
		v, err := strconv.ParseUint(raw, 10, 64)
		if err != nil || v < 1 || v > 300 {
			writeJSON(w, http.StatusBadRequest, map[string]string{
				"code":    "invalid_parameter",
				"message": "invalid timeout_secs",
			})
			return
		}
		timeoutSecs = v
	}
	hasIndex := r.URL.Query().Has("index")
	var reqIndex uint64
	if hasIndex {
		v, err := strconv.ParseUint(r.URL.Query().Get("index"), 10, 64)
		if err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{
				"code":    "invalid_parameter",
				"message": "invalid index",
			})
			return
		}
		reqIndex = v
	}

	m.mu.Lock()
	curVer, curSvc := m.snapshotLocked()
	ch := m.notifyCh
	m.mu.Unlock()

	if !hasIndex || reqIndex != curVer {
		writeJSON(w, http.StatusOK, map[string]interface{}{"index": curVer, "services": curSvc})
		return
	}

	timer := time.NewTimer(time.Duration(timeoutSecs) * time.Second)
	defer timer.Stop()
	select {
	case <-ch:
	case <-timer.C:
	case <-r.Context().Done():
		return
	case <-m.closedCh:
		return
	}

	m.mu.Lock()
	v, s := m.snapshotLocked()
	m.mu.Unlock()
	writeJSON(w, http.StatusOK, map[string]interface{}{"index": v, "services": s})
}

// ============================================================================
// 2. MockConfigServer
// ============================================================================

type mockConfig struct {
	server *httptest.Server

	mu         sync.Mutex
	data       map[string]map[string]json.RawMessage
	fail429Rem int
	requests   atomic.Int64
}

func startMockConfig() *mockConfig {
	m := &mockConfig{
		data: make(map[string]map[string]json.RawMessage),
	}
	m.server = httptest.NewServer(http.HandlerFunc(m.serveHTTP))
	return m
}

func (m *mockConfig) URL() string { return m.server.URL }
func (m *mockConfig) Close()      { m.server.Close() }

func (m *mockConfig) setValue(ns, key, rawJSON string) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.data[ns] == nil {
		m.data[ns] = make(map[string]json.RawMessage)
	}
	m.data[ns][key] = json.RawMessage(rawJSON)
}

func (m *mockConfig) failNext429(n int) {
	m.mu.Lock()
	m.fail429Rem = n
	m.mu.Unlock()
}

func (m *mockConfig) requestCount() int64 { return m.requests.Load() }

func (m *mockConfig) serveHTTP(w http.ResponseWriter, r *http.Request) {
	m.requests.Add(1)
	m.mu.Lock()
	hit429 := false
	if m.fail429Rem > 0 {
		m.fail429Rem--
		hit429 = true
	}
	m.mu.Unlock()

	if hit429 {
		w.Header().Set("Retry-After", "1")
		writeJSON(w, http.StatusTooManyRequests, map[string]string{
			"code":    "too_many_requests",
			"message": "rate limited",
		})
		return
	}

	tail := strings.TrimPrefix(r.URL.Path, "/api/v1/config/")
	parts := strings.Split(tail, "/")
	m.mu.Lock()
	defer m.mu.Unlock()
	if len(parts) == 1 && parts[0] != "" {
		ns, ok := m.data[parts[0]]
		if !ok {
			writeJSON(w, http.StatusNotFound, map[string]string{
				"code":    "config_not_found",
				"message": "namespace not found",
			})
			return
		}
		writeJSON(w, http.StatusOK, ns)
		return
	}
	if len(parts) == 2 {
		ns, ok := m.data[parts[0]]
		if !ok {
			writeJSON(w, http.StatusNotFound, map[string]string{
				"code":    "config_not_found",
				"message": "namespace not found",
			})
			return
		}
		val, ok := ns[parts[1]]
		if !ok {
			writeJSON(w, http.StatusNotFound, map[string]string{
				"code":    "config_not_found",
				"message": "key not found",
			})
			return
		}
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write(val)
		return
	}
	writeJSON(w, http.StatusNotFound, map[string]string{"code": "config_not_found", "message": "not found"})
}

// ============================================================================
// 3. MockMeshServer
// ============================================================================

type meshRespSpec struct {
	Status      int
	ContentType string
	Body        string
	Delay       time.Duration
}

type mockMesh struct {
	server *httptest.Server

	mu         sync.Mutex
	defaultRes meshRespSpec
	perService map[string]meshRespSpec
	recorded   []recordedRequest
	requests   atomic.Int64
}

func startMockMesh() *mockMesh {
	m := &mockMesh{
		defaultRes: meshRespSpec{Status: http.StatusOK, ContentType: "application/json", Body: `{"ok":true}`},
		perService: make(map[string]meshRespSpec),
	}
	m.server = httptest.NewServer(http.HandlerFunc(m.serveHTTP))
	return m
}

func (m *mockMesh) URL() string { return m.server.URL }
func (m *mockMesh) Close()      { m.server.Close() }

func (m *mockMesh) setDefault(spec meshRespSpec) {
	m.mu.Lock()
	m.defaultRes = spec
	m.mu.Unlock()
}

func (m *mockMesh) setService(service string, spec meshRespSpec) {
	m.mu.Lock()
	m.perService[service] = spec
	m.mu.Unlock()
}

func (m *mockMesh) requestCount() int64 { return m.requests.Load() }

func (m *mockMesh) recordedRequests() []recordedRequest {
	m.mu.Lock()
	defer m.mu.Unlock()
	out := make([]recordedRequest, len(m.recorded))
	copy(out, m.recorded)
	return out
}

func (m *mockMesh) serveHTTP(w http.ResponseWriter, r *http.Request) {
	body, _ := io.ReadAll(r.Body)
	m.requests.Add(1)
	tail := strings.TrimPrefix(r.URL.Path, "/proxy/")
	service := strings.SplitN(tail, "/", 2)[0]
	m.mu.Lock()
	m.recorded = append(m.recorded, recordedRequest{
		Method:  r.Method,
		Path:    r.URL.Path,
		Query:   r.URL.RawQuery,
		Headers: r.Header.Clone(),
		Body:    body,
	})
	spec, ok := m.perService[service]
	if !ok {
		spec = m.defaultRes
	}
	m.mu.Unlock()

	if spec.Delay > 0 {
		select {
		case <-time.After(spec.Delay):
		case <-r.Context().Done():
			return
		}
	}
	if spec.ContentType != "" {
		w.Header().Set("Content-Type", spec.ContentType)
	}
	w.WriteHeader(spec.Status)
	_, _ = w.Write([]byte(spec.Body))
}
