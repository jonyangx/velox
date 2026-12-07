/**
 * TypeScript SDK 子系统级隔离 E2E 本地 Mock Server 集合（BRD-006）。
 *
 * 契约严格对齐 velox-mono/docs/subsystems.md 与
 * velox-mono/docs/specs/003-velox-client/semantic-spec.md（BRD C7）：
 * - MockRegistry：模拟 velox-registry 全端点（注册/心跳/注销/服务列表/实例查询/watch 长轮询 + 故障注入）；
 * - MockConfig：模拟 velox-config 全端点（namespace 整读/单键读/404/可控次数 429 限流）；
 * - MockMesh：模拟 velox-mesh 数据面 /proxy/{service}[/*]（按服务编排响应、延迟与请求记录）。
 *
 * 全部绑定 127.0.0.1:0（真实本地回环端口），零外部依赖（仅用 node:http），
 * close() 主动唤醒挂起 watch 并关闭所有连接，确保 node:test 干净退出不挂起。
 */
import crypto from "node:crypto";
import http from "node:http";
import type {AddressInfo} from "node:net";
import type {InstanceView} from "../../src/index.js";

/** Mock Server 记录到的单条请求快照。 */
export interface RecordedRequest {
  method: string;
  path: string;
  query: string;
  headers: Record<string, string>;
  body: string;
}

/** MockMesh 响应编排规格。 */
export interface MockResponseSpec {
  status?: number;
  contentType?: string;
  body?: string;
  delayMs?: number;
}

/** 构造与 velox-registry InstanceView 严格对齐的健康实例。 */
export function mockInstance(
  service: string,
  address: string,
  port: number,
  metadata: Record<string, string> = {},
  healthy = true,
): InstanceView {
  return {
    id: crypto.randomUUID(),
    service,
    address,
    port,
    metadata: {...metadata},
    seconds_since_heartbeat: 0,
    healthy,
  };
}

/** 规范化请求头为全小写键映射。 */
function normalizeHeaders(headers: http.IncomingHttpHeaders): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [key, val] of Object.entries(headers)) {
    if (typeof val === "string") {
      out[key.toLowerCase()] = val;
    } else if (Array.isArray(val)) {
      out[key.toLowerCase()] = val.join(", ");
    }
  }
  return out;
}

/** 读取完整请求体文本。 */
function readBody(req: http.IncomingMessage): Promise<string> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    req.on("data", (chunk: Buffer) => chunks.push(chunk));
    req.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    req.on("error", reject);
  });
}

/** 写入 JSON 响应（已关闭响应安全跳过）。 */
function sendJson(
  res: http.ServerResponse,
  status: number,
  payload: unknown,
  extraHeaders: Record<string, string> = {},
): void {
  if (res.writableEnded || res.destroyed) {
    return;
  }
  res.writeHead(status, {
    "Content-Type": "application/json",
    ...extraHeaders,
  });
  res.end(JSON.stringify(payload));
}

/** 写入契约错误响应：严格 {"code":"<稳定标识>","message":"..."}（BRD C7）。 */
function sendError(
  res: http.ServerResponse,
  status: number,
  code: string,
  message: string,
  extraHeaders: Record<string, string> = {},
): void {
  sendJson(res, status, {code, message}, extraHeaders);
}

/** 在 127.0.0.1:0 监听并返回动态地址与端口。 */
function listenLoopback(server: http.Server): Promise<{baseUrl: string; port: number}> {
  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      server.removeListener("error", reject);
      const addr = server.address() as AddressInfo;
      resolve({baseUrl: `http://127.0.0.1:${addr.port}`, port: addr.port});
    });
  });
}

/** 关停 HTTP 服务并主动断开活跃 keep-alive 连接，避免 node:test 退出挂起。 */
function closeHttpServer(server: http.Server): Promise<void> {
  return new Promise((resolve) => {
    server.close(() => resolve());
    server.closeAllConnections();
  });
}

/** 可随连接中断或服务关闭取消的延迟等待。 */
function cancellableDelay(
  ms: number,
  res: http.ServerResponse,
  timers: Set<NodeJS.Timeout>,
): Promise<boolean> {
  if (ms <= 0) {
    return Promise.resolve(true);
  }
  return new Promise((resolve) => {
    let settled = false;
    const finish = (completed: boolean) => {
      if (settled) {
        return;
      }
      settled = true;
      clearTimeout(timer);
      timers.delete(timer);
      res.removeListener("close", onClose);
      resolve(completed);
    };
    const onClose = () => finish(false);
    const timer = setTimeout(() => finish(true), ms);
    timers.add(timer);
    res.once("close", onClose);
  });
}

/** 安全解码 URL 路径段。 */
function decodeSegment(seg: string): string {
  try {
    return decodeURIComponent(seg);
  } catch {
    return seg;
  }
}

// ============================================================================
// 1. MockRegistry
// ============================================================================

/** 本地 Mock Registry Server（对齐 velox-registry /api/v1/registry/* 契约）。 */
export class MockRegistry {
  readonly baseUrl: string;
  readonly port: number;

  private readonly server: http.Server;
  private version = 0;
  private readonly services = new Map<string, InstanceView[]>();
  private unavailable = false;
  private heartbeat404 = false;
  private persistFailed = false;
  private delayMs = 0;
  private closed = false;
  private readonly recorded: RecordedRequest[] = [];
  private readonly pendingWatches = new Set<() => void>();
  private readonly activeTimers = new Set<NodeJS.Timeout>();

  private constructor(server: http.Server, baseUrl: string, port: number) {
    this.server = server;
    this.baseUrl = baseUrl;
    this.port = port;
    server.on("request", (req, res) => {
      void this.handleRequest(req, res);
    });
  }

  /** 启动 MockRegistry，绑定 127.0.0.1 随机空闲端口。 */
  static async start(): Promise<MockRegistry> {
    const server = http.createServer();
    const {baseUrl, port} = await listenLoopback(server);
    return new MockRegistry(server, baseUrl, port);
  }

  /** 整体替换服务快照并推进 version（即时唤醒所有挂起 watch）。 */
  setServices(services: Record<string, InstanceView[]>): number {
    this.services.clear();
    for (const [name, list] of Object.entries(services)) {
      if (list.length > 0) {
        this.services.set(name, list.map((i) => ({...i, metadata: {...i.metadata}})));
      }
    }
    return this.bumpVersion();
  }

  /** 更新单个服务的实例列表并推进 version（空列表则移除服务）。 */
  setServiceInstances(service: string, instances: InstanceView[]): number {
    if (instances.length === 0) {
      this.services.delete(service);
    } else {
      this.services.set(service, instances.map((i) => ({...i, metadata: {...i.metadata}})));
    }
    return this.bumpVersion();
  }

  /** 故障开关：控制面整体不可用（503 service_unavailable）。 */
  setUnavailable(enabled: boolean): void {
    this.unavailable = enabled;
  }

  /** 故障开关：心跳返回 404 instance_not_found。 */
  setHeartbeat404(enabled: boolean): void {
    this.heartbeat404 = enabled;
  }

  /** 故障开关：注册/注销写穿落盘失败（500 persist_failed）。 */
  setPersistFailed(enabled: boolean): void {
    this.persistFailed = enabled;
  }

  /** 注入统一响应延迟毫秒。 */
  setDelayMs(ms: number): void {
    this.delayMs = Math.max(0, ms);
  }

  /** 已收到请求总数。 */
  get requestCount(): number {
    return this.recorded.length;
  }

  /** 已记录请求快照列表（按到达顺序）。 */
  get recordedRequests(): readonly RecordedRequest[] {
    return this.recorded;
  }

  /** 清空请求记录与计数。 */
  clearRecorded(): void {
    this.recorded.length = 0;
  }

  /** 关停服务：唤醒并结束全部挂起 watch，清理定时器并强制断开连接。 */
  async close(): Promise<void> {
    if (this.closed) {
      return;
    }
    this.closed = true;
    const watchers = Array.from(this.pendingWatches);
    this.pendingWatches.clear();
    for (const wake of watchers) {
      wake();
    }
    for (const timer of this.activeTimers) {
      clearTimeout(timer);
    }
    this.activeTimers.clear();
    await closeHttpServer(this.server);
  }

  private bumpVersion(): number {
    this.version += 1;
    const watchers = Array.from(this.pendingWatches);
    this.pendingWatches.clear();
    for (const wake of watchers) {
      wake();
    }
    return this.version;
  }

  private snapshotServices(): Record<string, InstanceView[]> {
    const out: Record<string, InstanceView[]> = {};
    for (const name of Array.from(this.services.keys()).sort()) {
      const list = this.services.get(name) ?? [];
      out[name] = list.map((i) => ({...i, metadata: {...i.metadata}}));
    }
    return out;
  }

  private async handleRequest(req: http.IncomingMessage, res: http.ServerResponse): Promise<void> {
    const method = (req.method ?? "GET").toUpperCase();
    const parsedUrl = new URL(req.url ?? "/", this.baseUrl);
    const path = parsedUrl.pathname;
    const query = parsedUrl.search.startsWith("?") ? parsedUrl.search.slice(1) : "";
    let body = "";
    try {
      body = await readBody(req);
    } catch {
      return;
    }

    this.recorded.push({
      method,
      path,
      query,
      headers: normalizeHeaders(req.headers),
      body,
    });

    if (this.delayMs > 0) {
      const ok = await cancellableDelay(this.delayMs, res, this.activeTimers);
      if (!ok || this.closed) {
        return;
      }
    }

    if (this.unavailable) {
      sendError(res, 503, "service_unavailable", "mock registry unavailable");
      return;
    }

    if (method === "GET" && path === "/healthz") {
      sendJson(res, 200, {status: "ok", service: "velox-registry"});
      return;
    }

    if (method === "GET" && path === "/api/v1/registry/services") {
      sendJson(res, 200, Array.from(this.services.keys()).sort());
      return;
    }

    if (method === "GET" && path === "/api/v1/registry/watch") {
      this.handleWatch(parsedUrl, res);
      return;
    }

    // /api/v1/registry/services/{name}/instances
    const instancesMatch = /^\/api\/v1\/registry\/services\/([^/]+)\/instances$/.exec(path);
    if (instancesMatch) {
      const service = decodeSegment(instancesMatch[1]);
      if (method === "POST") {
        this.handleRegister(service, body, res);
        return;
      }
      if (method === "GET") {
        this.handleListInstances(service, parsedUrl.searchParams.get("healthy"), res);
        return;
      }
    }

    // /api/v1/registry/services/{name}/instances/{id}/heartbeat
    const heartbeatMatch =
      /^\/api\/v1\/registry\/services\/([^/]+)\/instances\/([^/]+)\/heartbeat$/.exec(path);
    if (heartbeatMatch && method === "PUT") {
      const service = decodeSegment(heartbeatMatch[1]);
      const id = decodeSegment(heartbeatMatch[2]);
      this.handleHeartbeat(service, id, res);
      return;
    }

    // /api/v1/registry/services/{name}/instances/{id}
    const instanceIdMatch =
      /^\/api\/v1\/registry\/services\/([^/]+)\/instances\/([^/]+)$/.exec(path);
    if (instanceIdMatch && method === "DELETE") {
      const service = decodeSegment(instanceIdMatch[1]);
      const id = decodeSegment(instanceIdMatch[2]);
      this.handleDeregister(service, id, res);
      return;
    }

    sendError(res, 404, "service_not_found", `route not found: ${method} ${path}`);
  }

  private handleRegister(service: string, body: string, res: http.ServerResponse): void {
    let parsed: {address?: unknown; port?: unknown; metadata?: unknown};
    try {
      parsed = JSON.parse(body) as {address?: unknown; port?: unknown; metadata?: unknown};
    } catch (err) {
      sendError(res, 400, "invalid_parameter", `invalid JSON body: ${String(err)}`);
      return;
    }
    if (typeof parsed.address !== "string" || typeof parsed.port !== "number") {
      sendError(res, 400, "invalid_parameter", "address (string) and port (number) are required");
      return;
    }
    if (this.persistFailed) {
      sendError(res, 500, "persist_failed", "mock persist failure");
      return;
    }
    const metadata: Record<string, string> = {};
    if (parsed.metadata && typeof parsed.metadata === "object" && !Array.isArray(parsed.metadata)) {
      for (const [k, v] of Object.entries(parsed.metadata as Record<string, unknown>)) {
        metadata[k] = String(v);
      }
    }
    const inst = mockInstance(service, parsed.address, parsed.port, metadata, true);
    const list = this.services.get(service) ?? [];
    list.push(inst);
    this.services.set(service, list);
    this.bumpVersion();
    sendJson(res, 200, inst);
  }

  private handleListInstances(
    service: string,
    healthyParam: string | null,
    res: http.ServerResponse,
  ): void {
    const list = this.services.get(service);
    if (!list) {
      sendError(res, 404, "service_not_found", `service '${service}' not found`);
      return;
    }
    const healthyOnly = healthyParam === "true";
    const result = healthyOnly ? list.filter((i) => i.healthy) : list;
    sendJson(res, 200, result.map((i) => ({...i, metadata: {...i.metadata}})));
  }

  private handleHeartbeat(service: string, id: string, res: http.ServerResponse): void {
    if (this.heartbeat404) {
      sendError(res, 404, "instance_not_found", `instance '${id}' not found in service '${service}'`);
      return;
    }
    const list = this.services.get(service);
    const inst = list?.find((i) => i.id === id);
    if (!inst) {
      sendError(res, 404, "instance_not_found", `instance '${id}' not found in service '${service}'`);
      return;
    }
    inst.seconds_since_heartbeat = 0;
    inst.healthy = true;
    sendJson(res, 200, {ok: true});
  }

  private handleDeregister(service: string, id: string, res: http.ServerResponse): void {
    if (this.persistFailed) {
      sendError(res, 500, "persist_failed", "mock persist failure");
      return;
    }
    const list = this.services.get(service);
    if (!list) {
      sendError(res, 404, "instance_not_found", `instance '${id}' not found in service '${service}'`);
      return;
    }
    const next = list.filter((i) => i.id !== id);
    if (next.length === list.length) {
      sendError(res, 404, "instance_not_found", `instance '${id}' not found in service '${service}'`);
      return;
    }
    if (next.length === 0) {
      this.services.delete(service);
    } else {
      this.services.set(service, next);
    }
    this.bumpVersion();
    sendJson(res, 200, {ok: true});
  }

  private handleWatch(parsedUrl: URL, res: http.ServerResponse): void {
    const rawTimeout = parsedUrl.searchParams.get("timeout_secs");
    let timeoutSecs = 30;
    if (rawTimeout !== null) {
      const parsed = Number(rawTimeout);
      if (!Number.isInteger(parsed) || parsed < 1 || parsed > 300) {
        sendError(res, 400, "invalid_parameter", `invalid timeout_secs=${rawTimeout}`);
        return;
      }
      timeoutSecs = parsed;
    }

    const rawIndex = parsedUrl.searchParams.get("index");
    let clientIndex: number | undefined;
    if (rawIndex !== null) {
      const parsed = Number(rawIndex);
      if (!Number.isInteger(parsed) || parsed < 0) {
        sendError(res, 400, "invalid_parameter", `invalid index=${rawIndex}`);
        return;
      }
      clientIndex = parsed;
    }

    // 缺省或与当前 version 不等 → 立即返回最新快照。
    if (clientIndex === undefined || clientIndex !== this.version) {
      sendJson(res, 200, {index: this.version, services: this.snapshotServices()});
      return;
    }

    // 相等 index → 挂起至 version 变更或 timeout_secs 超时后返回 200。
    let done = false;
    const finish = () => {
      if (done) {
        return;
      }
      done = true;
      clearTimeout(timer);
      this.activeTimers.delete(timer);
      this.pendingWatches.delete(finish);
      res.removeListener("close", onClose);
      sendJson(res, 200, {index: this.version, services: this.snapshotServices()});
    };
    const onClose = () => {
      if (done) {
        return;
      }
      done = true;
      clearTimeout(timer);
      this.activeTimers.delete(timer);
      this.pendingWatches.delete(finish);
    };
    const timer = setTimeout(finish, timeoutSecs * 1000);
    this.activeTimers.add(timer);
    this.pendingWatches.add(finish);
    res.once("close", onClose);
  }
}

// ============================================================================
// 2. MockConfig
// ============================================================================

/** 本地 Mock Config Server（对齐 velox-config /api/v1/config/* 契约）。 */
export class MockConfig {
  readonly baseUrl: string;
  readonly port: number;

  private readonly server: http.Server;
  private readonly data = new Map<string, Map<string, unknown>>();
  private fail429Remaining = 0;
  private delayMs = 0;
  private closed = false;
  private readonly recorded: RecordedRequest[] = [];
  private readonly activeTimers = new Set<NodeJS.Timeout>();

  private constructor(server: http.Server, baseUrl: string, port: number) {
    this.server = server;
    this.baseUrl = baseUrl;
    this.port = port;
    server.on("request", (req, res) => {
      void this.handleRequest(req, res);
    });
  }

  /** 启动 MockConfig，绑定 127.0.0.1 随机空闲端口。 */
  static async start(): Promise<MockConfig> {
    const server = http.createServer();
    const {baseUrl, port} = await listenLoopback(server);
    return new MockConfig(server, baseUrl, port);
  }

  /** 写入配置键值（JSON 值原样保真）。 */
  setValue(namespace: string, key: string, value: unknown): void {
    let nsMap = this.data.get(namespace);
    if (!nsMap) {
      nsMap = new Map<string, unknown>();
      this.data.set(namespace, nsMap);
    }
    nsMap.set(key, structuredClone(value));
  }

  /** 删除指定键（空 namespace 同步移除）。 */
  removeKey(namespace: string, key: string): void {
    const nsMap = this.data.get(namespace);
    if (!nsMap) {
      return;
    }
    nsMap.delete(key);
    if (nsMap.size === 0) {
      this.data.delete(namespace);
    }
  }

  /** 让后续 n 次业务请求返回 429 too_many_requests（含 Retry-After: 1）。 */
  failNext429(n: number): void {
    this.fail429Remaining = Math.max(0, n);
  }

  /** 注入统一响应延迟毫秒。 */
  setDelayMs(ms: number): void {
    this.delayMs = Math.max(0, ms);
  }

  /** 已收到请求总数。 */
  get requestCount(): number {
    return this.recorded.length;
  }

  /** 已记录请求快照列表。 */
  get recordedRequests(): readonly RecordedRequest[] {
    return this.recorded;
  }

  /** 清空请求记录与计数。 */
  clearRecorded(): void {
    this.recorded.length = 0;
  }

  /** 关停服务并释放所有连接与定时器。 */
  async close(): Promise<void> {
    if (this.closed) {
      return;
    }
    this.closed = true;
    for (const timer of this.activeTimers) {
      clearTimeout(timer);
    }
    this.activeTimers.clear();
    await closeHttpServer(this.server);
  }

  private async handleRequest(req: http.IncomingMessage, res: http.ServerResponse): Promise<void> {
    const method = (req.method ?? "GET").toUpperCase();
    const parsedUrl = new URL(req.url ?? "/", this.baseUrl);
    const path = parsedUrl.pathname;
    const query = parsedUrl.search.startsWith("?") ? parsedUrl.search.slice(1) : "";
    let body = "";
    try {
      body = await readBody(req);
    } catch {
      return;
    }

    this.recorded.push({
      method,
      path,
      query,
      headers: normalizeHeaders(req.headers),
      body,
    });

    if (method === "GET" && path === "/healthz") {
      sendJson(res, 200, {status: "ok", service: "velox-config"});
      return;
    }

    if (this.delayMs > 0) {
      const ok = await cancellableDelay(this.delayMs, res, this.activeTimers);
      if (!ok || this.closed) {
        return;
      }
    }

    if (this.fail429Remaining > 0) {
      this.fail429Remaining -= 1;
      sendError(
        res,
        429,
        "too_many_requests",
        "并发请求已达上限 10，请稍后重试",
        {"Retry-After": "1"},
      );
      return;
    }

    if (method === "GET" && path === "/api/v1/config") {
      sendJson(res, 200, Array.from(this.data.keys()).sort());
      return;
    }

    // GET /api/v1/config/{ns}
    const nsMatch = /^\/api\/v1\/config\/([^/]+)$/.exec(path);
    if (nsMatch && method === "GET") {
      const ns = decodeSegment(nsMatch[1]);
      const nsMap = this.data.get(ns);
      if (!nsMap) {
        sendError(res, 404, "config_not_found", `config '*' not found in namespace '${ns}'`);
        return;
      }
      const obj: Record<string, unknown> = {};
      for (const [k, v] of nsMap.entries()) {
        obj[k] = structuredClone(v);
      }
      sendJson(res, 200, obj);
      return;
    }

    // GET /api/v1/config/{ns}/{key}
    const keyMatch = /^\/api\/v1\/config\/([^/]+)\/([^/]+)$/.exec(path);
    if (keyMatch && method === "GET") {
      const ns = decodeSegment(keyMatch[1]);
      const key = decodeSegment(keyMatch[2]);
      const nsMap = this.data.get(ns);
      if (!nsMap || !nsMap.has(key)) {
        sendError(res, 404, "config_not_found", `config '${key}' not found in namespace '${ns}'`);
        return;
      }
      sendJson(res, 200, structuredClone(nsMap.get(key)));
      return;
    }

    sendError(res, 404, "config_not_found", `route not found: ${method} ${path}`);
  }
}

// ============================================================================
// 3. MockMesh
// ============================================================================

/** 本地 Mock Mesh Server（对齐 velox-mesh /proxy/{service}[/*] 数据面契约）。 */
export class MockMesh {
  readonly baseUrl: string;
  readonly port: number;

  private readonly server: http.Server;
  private defaultResponse: Required<MockResponseSpec> = {
    status: 200,
    contentType: "application/json",
    body: JSON.stringify({ok: true}),
    delayMs: 0,
  };
  private readonly perService = new Map<string, Required<MockResponseSpec>>();
  private closed = false;
  private readonly recorded: RecordedRequest[] = [];
  private readonly activeTimers = new Set<NodeJS.Timeout>();

  private constructor(server: http.Server, baseUrl: string, port: number) {
    this.server = server;
    this.baseUrl = baseUrl;
    this.port = port;
    server.on("request", (req, res) => {
      void this.handleRequest(req, res);
    });
  }

  /** 启动 MockMesh，绑定 127.0.0.1 随机空闲端口。 */
  static async start(): Promise<MockMesh> {
    const server = http.createServer();
    const {baseUrl, port} = await listenLoopback(server);
    return new MockMesh(server, baseUrl, port);
  }

  /** 设置默认代理响应。 */
  setDefaultResponse(spec: MockResponseSpec): void {
    this.defaultResponse = {
      status: spec.status ?? 200,
      contentType: spec.contentType ?? "application/json",
      body: spec.body ?? JSON.stringify({ok: true}),
      delayMs: spec.delayMs ?? 0,
    };
  }

  /** 为指定服务设置编排响应。 */
  setServiceResponse(service: string, spec: MockResponseSpec): void {
    this.perService.set(service, {
      status: spec.status ?? 200,
      contentType: spec.contentType ?? "application/json",
      body: spec.body ?? JSON.stringify({ok: true}),
      delayMs: spec.delayMs ?? 0,
    });
  }

  /** 已收到请求总数。 */
  get requestCount(): number {
    return this.recorded.length;
  }

  /** 已记录请求快照列表。 */
  get recordedRequests(): readonly RecordedRequest[] {
    return this.recorded;
  }

  /** 清空请求记录与计数。 */
  clearRecorded(): void {
    this.recorded.length = 0;
  }

  /** 关停服务并释放所有连接与定时器。 */
  async close(): Promise<void> {
    if (this.closed) {
      return;
    }
    this.closed = true;
    for (const timer of this.activeTimers) {
      clearTimeout(timer);
    }
    this.activeTimers.clear();
    await closeHttpServer(this.server);
  }

  private async handleRequest(req: http.IncomingMessage, res: http.ServerResponse): Promise<void> {
    const method = (req.method ?? "GET").toUpperCase();
    const parsedUrl = new URL(req.url ?? "/", this.baseUrl);
    const path = parsedUrl.pathname;
    const query = parsedUrl.search.startsWith("?") ? parsedUrl.search.slice(1) : "";
    let body = "";
    try {
      body = await readBody(req);
    } catch {
      return;
    }

    if (method === "GET" && path === "/healthz") {
      sendJson(res, 200, {status: "ok", service: "velox-mesh"});
      return;
    }

    const proxyMatch = /^\/proxy\/([^/]+)(?:\/(.*))?$/.exec(path);
    if (!proxyMatch) {
      sendError(res, 404, "service_not_found", `route not found: ${method} ${path}`);
      return;
    }

    this.recorded.push({
      method,
      path,
      query,
      headers: normalizeHeaders(req.headers),
      body,
    });

    const service = decodeSegment(proxyMatch[1]);
    const spec = this.perService.get(service) ?? this.defaultResponse;

    if (spec.delayMs > 0) {
      const ok = await cancellableDelay(spec.delayMs, res, this.activeTimers);
      if (!ok || this.closed) {
        return;
      }
    }

    if (res.writableEnded || res.destroyed) {
      return;
    }
    res.writeHead(spec.status, {"Content-Type": spec.contentType});
    res.end(spec.body);
  }
}
