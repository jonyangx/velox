/**
 * velox-client TypeScript SDK 公开 API 汇出。
 * 跨语言语义规格（冻结口径）见 velox-mono/docs/specs/003-velox-client/semantic-spec.md。
 */
export {VeloxClient, createClient, installExitHooks} from "./client.js";
export type {ClientOptions, ClientSettings, SnapshotCacheSetting} from "./settings.js";
export {buildSettings, resolveEndpoint, watchHttpTimeoutMs} from "./settings.js";
export {VeloxError, normalizeError, ErrorKind, TransportKind} from "./errors.js";
export {
  readDefault,
  writeDefault,
  meshDefault,
  delayMs,
  exponentialDelayMs,
  applyFullJitter,
  type RetryPolicy,
} from "./retry.js";
export {
  ClientEvent,
  noopLogger,
  isSensitiveHeader,
  redactHeaderValue,
  SENSITIVE_HEADER_NAMES,
  type ClientLogger,
} from "./logger.js";
export {InjectTarget, type HeaderInjector, type InjectContext} from "./headers.js";
export {Snapshot, SnapshotCache, nowMs, type CachedEntry} from "./snapshot.js";
export {
  InstanceHandle,
  HeartbeatControl,
  DeregisterOutcome,
  registerRequest,
  type RegisterRequest,
  type InstanceView,
  type WatchResponse,
} from "./registry.js";
export {WatchHandle, clampWatchTimeout, shouldNotify, type ChangeEvent, type WatchCallback} from "./watch.js";
export {PollHandle, deepEqual, type ConfigPollCallback} from "./configcenter.js";
export {meshUrl, type MeshRequest, type MeshResponse} from "./mesh.js";
export {
  listServices,
  listInstancesRaw,
  listInstancesCached,
  refreshInstances,
} from "./discovery.js";
export {
  getConfig as getNamespaceValues,
  getConfigKey as getNamespaceKeyValue,
  configPoll as startConfigPoll,
} from "./configcenter.js";
export {invoke as invokeMesh} from "./mesh.js";
export {
  listServices as listServicesFn,
  listInstancesRaw as listInstancesFn,
  listInstancesCached as listInstancesCachedFn,
  refreshInstances as refreshInstancesFn,
} from "./discovery.js";
