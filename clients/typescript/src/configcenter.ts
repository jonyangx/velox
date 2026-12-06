/**
 * 配置读取与轮询 helper（FR-5/AC-5；语义规格 §5 冻结口径）：
 * 429 too_many_requests 归可重试退避消化；404 config_not_found 透传稳定 code；
 * poll 首次立即回调、JSON 语义相等比较、Stop 退出；不依赖任何服务端 watch 能力。
 */
import {VeloxError} from "./errors.js";
import {InjectTarget} from "./headers.js";
import type {VeloxClient} from "./client.js";

/** 配置轮询回调（值变化时触发；首次立即触发一次）。 */
export type ConfigPollCallback = (
  namespace: string,
  values: Record<string, unknown>,
) => void;

/** 配置轮询句柄（stop 优雅退出；幂等）。 */
export class PollHandle {
  constructor(private readonly abort: AbortController) {}

  /** 停止轮询任务。 */
  stop(): void {
    this.abort.abort();
  }
}

/** namespace 整读（GET /api/v1/config/{ns}；JSON 值原样保真）。 */
export async function getConfig(c: VeloxClient, namespace: string):
    Promise<Record<string, unknown>> {
  if (!namespace || namespace.trim() === "") {
    throw VeloxError.invalidParameter("namespace", "must not be empty");
  }
  const resp = await c.doJson<unknown>("GET",
      `${c.settings.configEndpoint}/api/v1/config/${namespace}`,
      InjectTarget.Config, "get_config", undefined, c.settings.retryRead);
  return resp as Record<string, unknown>;
}

/** 单键读取（GET /api/v1/config/{ns}/{key}；返回 JSON 原样值）。 */
export async function getConfigKey(c: VeloxClient, namespace: string, key: string):
    Promise<unknown> {
  if (!namespace || namespace.trim() === "") {
    throw VeloxError.invalidParameter("namespace", "must not be empty");
  }
  if (!key || key.trim() === "") {
    throw VeloxError.invalidParameter("key", "must not be empty");
  }
  return c.doJson<unknown>("GET",
      `${c.settings.configEndpoint}/api/v1/config/${namespace}/${key}`,
      InjectTarget.Config, "get_config_key", undefined, c.settings.retryRead);
}

/** 配置轮询 helper（首次立即回调；值与上次不同才再回调；intervalMs > 0 校验）。 */
export function configPoll(
  c: VeloxClient,
  namespace: string,
  intervalMs: number,
  cb: ConfigPollCallback,
): PollHandle {
  if (intervalMs <= 0) {
    throw VeloxError.invalidParameter("config_poll_interval_ms", "must be > 0");
  }
  const abort = new AbortController();
  void pollLoop(c, abort.signal, namespace, intervalMs, cb);
  return new PollHandle(abort);
}

async function pollLoop(
  c: VeloxClient,
  signal: AbortSignal,
  namespace: string,
  intervalMs: number,
  cb: ConfigPollCallback,
): Promise<void> {
  let last: Record<string, unknown> | undefined;
  while (!signal.aborted && !c.isClosed()) {
    // 拉取失败按读重试策略已在传输层消化；仍失败则本轮放弃，下轮再试。
    try {
      const values = await getConfig(c, namespace);
      if (last === undefined || !deepEqual(last, values)) {
        last = values;
        cb(namespace, values);
      }
    } catch {
      // 本轮放弃（轮询容忍失败；close 后由循环条件退出）
    }
    const completed = await new Promise<boolean>((resolve) => {
      if (signal.aborted) {
        resolve(false);
        return;
      }
      const timer = setTimeout(() => {
        signal.removeEventListener("abort", onAbort);
        resolve(true);
      }, intervalMs);
      const onAbort = () => {
        clearTimeout(timer);
        resolve(false);
      };
      signal.addEventListener("abort", onAbort, {once: true});
    });
    if (!completed) {
      return;
    }
  }
}

/** JSON 值语义相等（对象键序无关；与 Rust serde Value 相等一致）。 */
export function deepEqual(a: unknown, b: unknown): boolean {
  if (a === b) {
    return true;
  }
  if (typeof a !== typeof b || a === null || b === null) {
    return false;
  }
  if (Array.isArray(a) && Array.isArray(b)) {
    if (a.length !== b.length) {
      return false;
    }
    return a.every((v, i) => deepEqual(v, b[i]));
  }
  if (typeof a === "object" && typeof b === "object") {
    const oa = a as Record<string, unknown>;
    const ob = b as Record<string, unknown>;
    const ka = Object.keys(oa);
    const kb = Object.keys(ob);
    if (ka.length !== kb.length) {
      return false;
    }
    return ka.every((k) => k in ob && deepEqual(oa[k], ob[k]));
  }
  return false;
}
