/**
 * watch 长轮询订阅（FR-4/AC-4 四分支；语义规格 §4 冻结口径）。
 * 状态机：首轮缺省 index 立即快照 → 循环带 index 长轮询（timeout_secs 钳制 ≤300 后发出）→
 * 响应内 index 纠正本地游标 → 空转不回调、index 变化才回调 →
 * 失败按读退避重建（E8）并从最后 index 恢复 → stop/close 退出。
 */
import {VeloxError} from "./errors.js";
import {ClientEvent} from "./logger.js";
import {InjectTarget} from "./headers.js";
import {delayMs, sleepMs} from "./retry.js";
import {watchHttpTimeoutMs} from "./settings.js";
import {normalizeError} from "./errors.js";
import type {VeloxClient} from "./client.js";
import type {InstanceView, WatchResponse} from "./registry.js";

/** watch 变更事件（响应内 index + 全量服务快照）。 */
export interface ChangeEvent {
  index: number;
  services: Record<string, InstanceView[]>;
}

/** watch 回调（消费主形态；index 变化才触发）。 */
export type WatchCallback = (event: ChangeEvent) => void;

/** watch 会话句柄（Stop 优雅退出）。 */
export class WatchHandle {
  constructor(
    private readonly abort: AbortController,
    private readonly callbacks: Set<WatchCallback>,
  ) {}

  /** 注册回调（跨语言主形态；index 变化才触发）。 */
  onChange(cb: WatchCallback): void {
    this.callbacks.add(cb);
  }

  /** SPI：会话循环派发事件（业务勿直接调用）。 */
  dispatch(event: ChangeEvent): void {
    for (const cb of this.callbacks) {
      cb(event);
    }
  }

  /** 优雅退出长轮询任务（幂等）。 */
  stop(): void {
    this.abort.abort();
  }
}

/** 纯函数：watch timeout 钳制（>300 → 300；<1 → 1；语义规格 §4 冻结）。 */
export function clampWatchTimeout(requestedSecs: number): number {
  return Math.max(1, Math.min(requestedSecs, 300));
}

/** 纯函数：是否回调（index 变化才回调；首轮未通知 → 回调）。 */
export function shouldNotify(hasNotified: boolean, lastNotified: number, respIndex: number):
    boolean {
  return !hasNotified || lastNotified !== respIndex;
}

/** 启动会话循环（client.watch 专用入口；异步后台任务）。 */
export function startWatchSession(client: VeloxClient, handle: WatchHandle,
    signal: AbortSignal): void {
  void watchSessionLoop(client, handle, signal);
}

async function watchSessionLoop(client: VeloxClient, handle: WatchHandle,
    signal: AbortSignal): Promise<void> {
  // TS 侧 2^53 精度安全域：index 超界拒绝（semantic-spec §4 注记）。
  const safeIndex = (n: unknown): number => {
    const v = Number(n);
    if (!Number.isSafeInteger(v) || v < 0) {
      throw VeloxError.unknownResponse(200, `watch index out of safe range: ${String(n)}`);
    }
    return v;
  };
  const timeoutSecs = clampWatchTimeout(client.settings.watchTimeoutSecs);
  const httpTimeoutMs = watchHttpTimeoutMs(client.settings);
  let cursor: number | undefined;
  let lastNotified: number | undefined;
  let attempt = 0;
  while (!signal.aborted && !client.isClosed()) {
    let url =
      `${client.settings.registryEndpoint}/api/v1/registry/watch?timeout_secs=${timeoutSecs}`;
    if (cursor !== undefined) {
      url += `&index=${cursor}`;
    }
    let status: number;
    let bodyText: string;
    try {
      const resp = await client.executeWithRetry("GET", url, InjectTarget.Registry, "watch",
          undefined, undefined, client.settings.retryRead, httpTimeoutMs, signal);
      status = resp.status;
      bodyText = resp.body;
    } catch (err) {
      if (signal.aborted || client.isClosed()) {
        return;
      }
      attempt++;
      const detail = err instanceof VeloxError ? err.describe() : String(err);
      client.emit(ClientEvent.WatchReconnect,
          `attempt=${attempt} cursor=${String(cursor)} error=${detail}`);
      if (!(await sleepMs(delayMs(client.settings.retryRead, attempt), signal))) {
        return;
      }
      continue;
    }
    if (!(status >= 200 && status < 300)) {
      attempt++;
      const verr = normalizeError(status, bodyText);
      client.emit(ClientEvent.WatchReconnect,
          `attempt=${attempt} cursor=${String(cursor)} error=${verr.describe()}`);
      if (!(await sleepMs(delayMs(client.settings.retryRead, attempt), signal))) {
        return;
      }
      continue;
    }
    attempt = 0;
    let parsed: WatchResponse;
    try {
      const tree = JSON.parse(bodyText) as WatchResponse;
      parsed = {index: safeIndex(tree.index), services: tree.services ?? {}};
    } catch (err) {
      // 响应非合法 JSON / index 超精度：按读退避重建（与传输失败同路径，E8）。
      attempt++;
      const detail = err instanceof VeloxError ? err.describe() : String(err);
      client.emit(ClientEvent.WatchReconnect,
          `attempt=${attempt} cursor=${String(cursor)} error=${detail}`);
      if (!(await sleepMs(delayMs(client.settings.retryRead, attempt), signal))) {
        return;
      }
      continue;
    }
    // 以响应内 index 纠正本地游标（无窗口丢失）；空转不回调、index 变化才回调。
    cursor = parsed.index;
    if (shouldNotify(lastNotified !== undefined, lastNotified ?? 0, parsed.index)) {
      lastNotified = parsed.index;
      handle.dispatch({index: parsed.index, services: parsed.services});
    }
  }
}
