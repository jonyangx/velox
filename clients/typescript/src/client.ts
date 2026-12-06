/**
 * velox 客户端（进程内库；TypeScript 实现）。
 * 封装三件套既有 /api/v1/ HTTP+JSON 业务接入面（服务端零改造）。
 * 跨语言语义规格（冻结口径）见 velox-mono/docs/specs/003-velox-client/semantic-spec.md。
 */
import {classifyFetchError, normalizeError, TransportKind, VeloxError} from "./errors.js";
import {InjectTarget} from "./headers.js";
import type {HeaderInjector, InjectContext} from "./headers.js";
import {ClientEvent, ClientLogger, noopLogger} from "./logger.js";
import {delayMs, sleepMs} from "./retry.js";
import {
  buildSettings,
  watchHttpTimeoutMs,
  type ClientOptions,
  type ClientSettings,
} from "./settings.js";
import {SnapshotCache, type Snapshot} from "./snapshot.js";
import type {InstanceView, RegisterRequest, DeregisterOutcome} from "./registry.js";
import {InstanceHandle} from "./registry.js";
import {
  listServices as discoveryListServices,
  listInstancesRaw,
  listInstancesCached as discoveryListInstancesCached,
  refreshInstances as discoveryRefreshInstances,
} from "./discovery.js";
import {
  WatchHandle,
  type WatchCallback,
  startWatchSession,
} from "./watch.js";
import {
  PollHandle,
  type ConfigPollCallback,
  getConfig as configGetNamespace,
  getConfigKey as configGetKey,
  configPoll as configPollStart,
} from "./configcenter.js";
import {invoke as meshInvoke, type MeshRequest, type MeshResponse} from "./mesh.js";

/** 传输层执行结果（非 2xx 时仍返回 payload，由调用方归一——mesh 需保留原文）。 */
export interface ExecResult {
  status: number;
  headers: Record<string, string>;
  body: string;
}

/**
 * velox 客户端。createClient(options) 产出（API 形态映射冻结口径）。
 * 退出兜底：close() 停全部后台任务并尽力而为注销（2s/实例，E7）；
 * 进程信号钩子见 installExitHooks（映射表口径：process.on SIGINT/SIGTERM）。
 */
export class VeloxClient {
  readonly settings: ClientSettings;
  private injector: HeaderInjector | undefined;
  private logger: ClientLogger = noopLogger;
  private closed = false;
  /** 总停止信号（close 后全部后台任务退出）。 */
  private readonly master = new AbortController();
  private readonly liveHandles = new Map<string, InstanceHandle>();
  /** SPI：发现快照缓存（discovery 模块使用）。 */
  readonly discoveryCache = new SnapshotCache<InstanceView[]>();

  constructor(settings: ClientSettings) {
    this.settings = settings;
  }

  /** 设置 header 注入器（作用于全部出站请求；默认不注入任何头，AC-8③）。 */
  setHeaderInjector(injector: HeaderInjector): void {
    this.injector = injector;
  }

  /** 设置日志钩子（默认 no-op；不接管全局日志）。 */
  setLogger(logger: ClientLogger): void {
    this.logger = logger ?? noopLogger;
  }

  /** 客户端是否已 close。 */
  isClosed(): boolean {
    return this.closed;
  }

  /** SPI：发出事件（无 logger 时 no-op）。 */
  emit(event: ClientEvent, detail: string): void {
    this.logger.event(event, detail);
  }

  /** SPI：后台任务共享的总停止信号。 */
  masterSignal(): AbortSignal {
    return this.master.signal;
  }

  /** SPI：注销完成移除登记。 */
  untrackLiveHandle(id: string): void {
    this.liveHandles.delete(id);
  }

  ensureOpen(): void {
    if (this.closed) {
      throw VeloxError.closed();
    }
  }

  // —— FR-2 生命周期（写操作默认 max_attempts=1 快速失败） ——

  /** 注册实例并启动内置心跳任务（间隔默认 ttl/3；重复 register = 新实例，业务应避免）。 */
  async register(req: RegisterRequest): Promise<InstanceHandle> {
    this.ensureOpen();
    if (!req.service || req.service.trim() === "") {
      throw VeloxError.invalidParameter("service", "must not be empty");
    }
    if (!req.address || req.address.trim() === "") {
      throw VeloxError.invalidParameter("address", "must not be empty");
    }
    const url =
      `${this.settings.registryEndpoint}/api/v1/registry/services/${req.service}/instances`;
    const body = {
      address: req.address,
      port: req.port,
      metadata: req.metadata ?? {},
    };
    let respId: string;
    try {
      const resp = await this.doJson<{id?: string}>("POST", url, InjectTarget.Registry,
          "register", body, this.settings.retryWrite);
      respId = String(resp.id ?? "");
    } catch (err) {
      const detail = err instanceof VeloxError ? err.describe() : String(err);
      this.emit(ClientEvent.RegisterFailed, `service=${req.service} error=${detail}`);
      this.emit(ClientEvent.WriteFailFast, "register failed fast");
      throw err;
    }
    if (respId === "") {
      throw VeloxError.unknownResponse(200, "register response missing id");
    }
    this.emit(ClientEvent.RegisterOk, `service=${req.service}`);
    const handle = new InstanceHandle(respId, req.service, this,
        this.settings.heartbeatIntervalSecs);
    this.liveHandles.set(respId, handle);
    return handle;
  }

  /** 注销实例（幂等：本地已注销 / 服务端 404 均 AlreadyDeregistered）。 */
  async deregister(handle: InstanceHandle): Promise<DeregisterOutcome> {
    this.ensureOpen();
    return handle.deregister();
  }

  // —— FR-3 发现（委托 discovery 模块） ——

  /** 服务名列表（GET /api/v1/registry/services；读操作重试策略）。 */
  async listServices(): Promise<string[]> {
    this.ensureOpen();
    return discoveryListServices(this);
  }

  /** 实例列表（healthyOnly=true 走服务端 ?healthy=true 过滤）。 */
  async listInstances(service: string, healthyOnly: boolean): Promise<InstanceView[]> {
    this.ensureOpen();
    return listInstancesRaw(this, service, healthyOnly);
  }

  /** 带缓存的实例列表（需启用 snapshot_cache；降级读带标识）。 */
  async listInstancesCached(service: string, healthyOnly: boolean):
      Promise<Snapshot<InstanceView[]>> {
    this.ensureOpen();
    return discoveryListInstancesCached(this, service, healthyOnly);
  }

  /** 显式刷新缓存（强制 live 拉取并更新快照）。 */
  async refreshInstances(service: string, healthyOnly: boolean): Promise<InstanceView[]> {
    this.ensureOpen();
    return discoveryRefreshInstances(this, service, healthyOnly);
  }

  // —— FR-4 订阅（委托 watch 模块） ——

  /** 新建 watch 会话（单长轮询异步循环；onChange 注册回调）。 */
  watch(cb?: WatchCallback): WatchHandle {
    this.ensureOpen();
    const abort = new AbortController();
    const handle = new WatchHandle(abort, new Set<WatchCallback>());
    if (cb) {
      handle.onChange(cb);
    }
    startWatchSession(this, handle, abort.signal);
    return handle;
  }

  // —— FR-5 配置（委托 configcenter 模块） ——

  /** namespace 整读（GET /api/v1/config/{ns}；JSON 值原样保真）。 */
  async getConfig(namespace: string): Promise<Record<string, unknown>> {
    this.ensureOpen();
    return configGetNamespace(this, namespace);
  }

  /** 单键读取（GET /api/v1/config/{ns}/{key}）。 */
  async getConfigKey(namespace: string, key: string): Promise<unknown> {
    this.ensureOpen();
    return configGetKey(this, namespace, key);
  }

  /** 配置轮询 helper（首次立即回调；值与上次不同才再回调；intervalMs > 0）。 */
  configPoll(namespace: string, intervalMs: number, cb: ConfigPollCallback): PollHandle {
    this.ensureOpen(); // 同步校验（句柄形态 API，校验失败同步抛出）
    return configPollStart(this, namespace, intervalMs, cb);
  }

  // —— FR-6 mesh（委托 mesh 模块） ——

  /** mesh 数据面便捷调用（服务名 → URL；非 2xx 归结构化错误；默认不重试）。 */
  async invoke(req: MeshRequest): Promise<MeshResponse> {
    this.ensureOpen();
    return meshInvoke(this, req);
  }

  // —— NFR-3 统一优雅退出 ——

  /**
   * 关停所有后台任务（心跳/watch/poll；幂等），随后对仍注册中的实例做尽力而为兜底注销
   * （限时 2s/实例，结果仅记 E7）。规格明示：兜底不保证成功，显式 deregister 是主 API；
   * 未注销退出由 registry TTL 剔除兜底。close 后所有 API 抛 Kind.Closed。
   */
  async close(): Promise<void> {
    if (this.closed) {
      return;
    }
    this.closed = true;
    this.master.abort();
    // 尽力而为兜底注销（E7；与 Rust Drop 兜底同口径：限时 2s、不阻塞退出、不保证成功）。
    const handles = Array.from(this.liveHandles.values());
    this.liveHandles.clear();
    for (const h of handles) {
      if (!h.markAutoDeregistering()) {
        continue;
      }
      const url =
        `${this.settings.registryEndpoint}/api/v1/registry/services/${h.service}/instances/${h.id}`;
      let detail = "ok";
      try {
        // 独立 2s 超时信号（master 已 abort——兜底请求不能再复用总停止信号，
        // 与 Rust Drop 兜底/Go Close 兜底口径一致：限时 2s 的 fire-and-forget）。
        await this.doOk("DELETE", url, InjectTarget.Registry, "auto_deregister",
            this.settings.retryWrite, AbortSignal.timeout(2000));
      } catch (err) {
        detail = err instanceof VeloxError ? `failed: ${err.describe()}` : "timeout";
      }
      this.emit(ClientEvent.AutoDeregisterTriggered,
          `service=${h.service} id=${h.id} result=${detail}`);
    }
  }

  // —— 传输层（注入点单一出口 + 重试 + 错误归一；AC-8② / 语义规格 §2.2-§2.4） ——

  /** 出站请求构造（注入点单一出口：默认头 + 调用方显式头 + 注入器）。 */
  private buildHeaders(
    target: InjectTarget,
    operation: string,
    explicit?: Record<string, string>,
    hasBody?: boolean,
  ): Record<string, string> {
    const headers: Record<string, string> = {};
    for (const [k, v] of this.settings.defaultHeaders) {
      headers[k] = v;
    }
    if (explicit) {
      Object.assign(headers, explicit);
    }
    const inj = this.injector;
    if (inj) {
      const ctx: InjectContext = {target, operation};
      inj(ctx, headers);
    }
    if (hasBody && headers["Content-Type"] === undefined &&
        headers["content-type"] === undefined) {
      // JSON 请求体必须带 content-type（真实 registry 的 axum Json 提取器按 content-type 判定）。
      headers["Content-Type"] = "application/json";
    }
    return headers;
  }

  /** SPI：单次尝试（传输错误抛 VeloxError，可重试性由调用方按冻结分类判定）。 */
  async fetchOnce(
    method: string,
    url: string,
    target: InjectTarget,
    operation: string,
    explicit: Record<string, string> | undefined,
    body: string | undefined,
    timeoutMs: number,
    signal: AbortSignal,
  ): Promise<ExecResult> {
    const headers = this.buildHeaders(target, operation, explicit, body !== undefined);
    const timeoutSignal = AbortSignal.any([signal, AbortSignal.timeout(timeoutMs)]);
    let resp: Response;
    try {
      resp = await fetch(url, {method, headers, body, signal: timeoutSignal});
    } catch (err) {
      if (signal.aborted) {
        throw VeloxError.transport(TransportKind.Other, url);
      }
      throw VeloxError.transport(classifyFetchError(err), url);
    }
    const respHeaders: Record<string, string> = {};
    resp.headers.forEach((v, k) => {
      respHeaders[k] = v;
    });
    const respBody = await resp.text();
    return {status: resp.status, headers: respHeaders, body: respBody};
  }

  /** SPI：带重试的执行（语义规格 §2.2/§2.3 冻结循环；非 2xx 可重试类别在传输层消化）。 */
  async executeWithRetry(
    method: string,
    url: string,
    target: InjectTarget,
    operation: string,
    explicit: Record<string, string> | undefined,
    body: string | undefined,
    policy: {maxAttempts: number},
    timeoutMs: number,
    signal: AbortSignal,
  ): Promise<ExecResult> {
    let attempt = 1;
    for (;;) {
      let resp: ExecResult;
      try {
        resp = await this.fetchOnce(method, url, target, operation, explicit, body,
            timeoutMs > 0 ? timeoutMs : this.settings.requestTimeoutMs, signal);
      } catch (err) {
        const verr = err instanceof VeloxError
          ? err
          : VeloxError.transport(classifyFetchError(err), url);
        if (!verr.isRetryable() || attempt >= Math.max(policy.maxAttempts, 1)) {
          throw verr;
        }
        if (!(await sleepMs(delayMs(this.settings.retryRead, attempt), signal))) {
          throw VeloxError.transport(TransportKind.Other, url);
        }
        attempt++;
        continue;
      }
      if (resp.status >= 200 && resp.status < 300) {
        return resp;
      }
      const verr = normalizeError(resp.status, resp.body);
      if (!verr.isRetryable() || attempt >= Math.max(policy.maxAttempts, 1)) {
        return resp;
      }
      if (!(await sleepMs(delayMs(this.settings.retryRead, attempt), signal))) {
        throw VeloxError.transport(TransportKind.Other, url);
      }
      attempt++;
    }
  }

  /** SPI：发送并解析 JSON 响应（2xx；语义规格 §2.4；泛型由调用方声明期望形态）。 */
  async doJson<T = unknown>(
    method: string,
    url: string,
    target: InjectTarget,
    operation: string,
    body: unknown,
    policy: {maxAttempts: number},
    signal?: AbortSignal,
  ): Promise<T> {
    let raw: string | undefined;
    if (body !== undefined) {
      raw = JSON.stringify(body);
    }
    const resp = await this.executeWithRetry(method, url, target, operation, undefined, raw,
        policy, 0, signal ?? this.masterSignal());
    if (!(resp.status >= 200 && resp.status < 300)) {
      throw normalizeError(resp.status, resp.body);
    }
    if (resp.body.trim() === "") {
      return {} as T;
    }
    try {
      return JSON.parse(resp.body) as T;
    } catch {
      throw VeloxError.unknownResponse(resp.status,
          `invalid JSON response: ${resp.body.slice(0, 120)}`);
    }
  }

  /** SPI：发送并断言成功（{"ok":true} 类响应）。 */
  async doOk(
    method: string,
    url: string,
    target: InjectTarget,
    operation: string,
    policy: {maxAttempts: number},
    signal?: AbortSignal,
  ): Promise<void> {
    const resp = await this.executeWithRetry(method, url, target, operation, undefined,
        undefined, policy, 0, signal ?? this.masterSignal());
    if (!(resp.status >= 200 && resp.status < 300)) {
      throw normalizeError(resp.status, resp.body);
    }
  }
}

/** createClient（API 形态映射冻结口径）：构建并校验设置后产出客户端。 */
export function createClient(options: ClientOptions = {}): VeloxClient {
  return new VeloxClient(buildSettings(options));
}

/** 进程信号钩子兜底（映射表口径）：SIGINT/SIGTERM → close → exit。显式 deregister 是主 API。 */
export function installExitHooks(client: VeloxClient): void {
  const handler = () => {
    void client.close().finally(() => process.exit(0));
  };
  process.once("SIGINT", handler);
  process.once("SIGTERM", handler);
}

/** watch HTTP 读超时毫秒再导出（watch 模块 import 自 settings；此处为便利引用）。 */
export {watchHttpTimeoutMs};
