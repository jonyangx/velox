/**
 * 客户端设置（语义规格 §1.1 设置表冻结口径）。
 * 地址解析优先级冻结：构造参数 > 环境变量 VELOX_CLIENT__* > 默认值；
 * createClient 做全量校验，非法参数抛 Kind.InvalidParameter。
 */
import {VeloxError} from "./errors.js";
import {readDefault, writeDefault, meshDefault, RetryPolicy} from "./retry.js";

/** 快照缓存设置（默认禁用；语义规格 §1.1）。 */
export interface SnapshotCacheSetting {
  /** 是否启用缓存：二次读取命中快照；超过 maxStalenessSecs 触发 live 刷新，失败则降级。 */
  enabled: boolean;
  /** 后台刷新间隔秒（0 = 未启用后台刷新；启用时须 ≥1）。 */
  refreshIntervalSecs?: number;
  /** 最大陈旧容忍秒（显式传值；推荐默认 30；0 = 仅「拉取时刻」内命中，供降级断言测试）。 */
  maxStalenessSecs: number;
}

/** 客户端设置（已校验的完整形态；经 createClient(options) 产出）。 */
export interface ClientSettings {
  registryEndpoint: string;
  configEndpoint: string;
  meshEndpoint: string;
  heartbeatTtlSecs: number;
  heartbeatIntervalSecs: number;
  requestTimeoutMs: number;
  watchTimeoutSecs: number;
  watchRequestMarginMs: number;
  retryRead: RetryPolicy;
  retryWrite: RetryPolicy;
  retryMesh: RetryPolicy;
  snapshotCache: SnapshotCacheSetting;
  configPollIntervalMs: number;
  /** 默认 header（键值对，按序追加）。 */
  defaultHeaders: Array<[string, string]>;
}

/** 创建选项（全部可选；未设置项走 env > 默认）。 */
export interface ClientOptions {
  registryEndpoint?: string;
  configEndpoint?: string;
  meshEndpoint?: string;
  heartbeatTtlSecs?: number;
  heartbeatIntervalSecs?: number;
  requestTimeoutMs?: number;
  watchTimeoutSecs?: number;
  watchRequestMarginMs?: number;
  retryRead?: RetryPolicy;
  retryWrite?: RetryPolicy;
  retryMesh?: RetryPolicy;
  snapshotCache?: SnapshotCacheSetting;
  configPollIntervalMs?: number;
  defaultHeaders?: Array<[string, string]>;
}

/** env 查找函数（测试可注入）。 */
export type EnvLookup = (key: string) => string | undefined;

const defaultEnvLookup: EnvLookup = (key) =>
  typeof process !== "undefined" ? process.env?.[key] : undefined;

/** resolveEndpoint：构造参数 > 环境变量 > 默认值（语义规格 §1.2 冻结；导出供测试）。 */
export function resolveEndpoint(
  name: string,
  explicit: string | undefined,
  envKey: string,
  defaultValue: string,
  envLookup: EnvLookup = defaultEnvLookup,
): string {
  let raw = defaultValue;
  if (explicit !== undefined && explicit !== "") {
    raw = explicit;
  } else {
    const env = envLookup(envKey);
    if (env !== undefined && env !== "") {
      raw = env;
    }
  }
  let parsed: URL;
  try {
    parsed = new URL(raw);
  } catch {
    throw VeloxError.invalidParameter(name, `invalid URL '${raw}'`);
  }
  if ((parsed.protocol !== "http:" && parsed.protocol !== "https:") || parsed.hostname === "") {
    throw VeloxError.invalidParameter(name, `must be absolute http(s) URL, got '${raw}'`);
  }
  return raw.replace(/\/+$/, "");
}

/** 构建并全量校验设置（语义规格 §1.1 校验列）。 */
export function buildSettings(
  options: ClientOptions = {},
  envLookup: EnvLookup = defaultEnvLookup,
): ClientSettings {
  const registryEndpoint = resolveEndpoint(
    "registry_endpoint", options.registryEndpoint, "VELOX_CLIENT__REGISTRY_ENDPOINT",
    "http://127.0.0.1:8300", envLookup);
  const configEndpoint = resolveEndpoint(
    "config_endpoint", options.configEndpoint, "VELOX_CLIENT__CONFIG_ENDPOINT",
    "http://127.0.0.1:8200", envLookup);
  const meshEndpoint = resolveEndpoint(
    "mesh_endpoint", options.meshEndpoint, "VELOX_CLIENT__MESH_ENDPOINT",
    "http://127.0.0.1:8100", envLookup);

  const heartbeatTtlSecs = options.heartbeatTtlSecs ?? 30;
  if (heartbeatTtlSecs < 1) {
    throw VeloxError.invalidParameter("heartbeat_ttl_secs", "must be >= 1");
  }
  let heartbeatIntervalSecs: number;
  if (options.heartbeatIntervalSecs !== undefined) {
    heartbeatIntervalSecs = options.heartbeatIntervalSecs;
    if (heartbeatIntervalSecs < 1 || heartbeatIntervalSecs >= heartbeatTtlSecs) {
      throw VeloxError.invalidParameter(
        "heartbeat_interval_secs",
        `must satisfy 1 <= x < heartbeat_ttl_secs(${heartbeatTtlSecs}), got ${heartbeatIntervalSecs}`);
    }
  } else {
    heartbeatIntervalSecs = Math.max(Math.floor(heartbeatTtlSecs / 3), 1);
  }

  const requestTimeoutMs = options.requestTimeoutMs ?? 5000;
  if (requestTimeoutMs < 1) {
    throw VeloxError.invalidParameter("request_timeout_ms", "must be >= 1");
  }
  const watchTimeoutSecs = options.watchTimeoutSecs ?? 30;
  if (watchTimeoutSecs < 1 || watchTimeoutSecs > 300) {
    throw VeloxError.invalidParameter(
      "watch_timeout_secs", `must satisfy 1 <= x <= 300, got ${watchTimeoutSecs}`);
  }
  const watchRequestMarginMs = options.watchRequestMarginMs ?? 5000;

  const retryRead = options.retryRead ?? readDefault();
  const retryWrite = options.retryWrite ?? writeDefault();
  const retryMesh = options.retryMesh ?? meshDefault();
  for (const [name, policy] of [
    ["retry_read", retryRead],
    ["retry_write", retryWrite],
    ["retry_mesh", retryMesh],
  ] as Array<[string, RetryPolicy]>) {
    if (policy.maxAttempts < 1) {
      throw VeloxError.invalidParameter(name, "max_attempts must be >= 1");
    }
  }

  const snapshotCache = options.snapshotCache ?? {enabled: false, maxStalenessSecs: 30};
  const configPollIntervalMs = options.configPollIntervalMs ?? 30000;
  if (configPollIntervalMs <= 0) {
    throw VeloxError.invalidParameter("config_poll_interval_ms", "must be > 0");
  }

  return {
    registryEndpoint,
    configEndpoint,
    meshEndpoint,
    heartbeatTtlSecs,
    heartbeatIntervalSecs,
    requestTimeoutMs,
    watchTimeoutSecs,
    watchRequestMarginMs,
    retryRead,
    retryWrite,
    retryMesh,
    snapshotCache,
    configPollIntervalMs,
    defaultHeaders: options.defaultHeaders ?? [],
  };
}

/** watch HTTP 读超时毫秒（watch_timeout_secs*1000 + margin；语义规格 §4）。 */
export function watchHttpTimeoutMs(s: ClientSettings): number {
  return s.watchTimeoutSecs * 1000 + s.watchRequestMarginMs;
}
