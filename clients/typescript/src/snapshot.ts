/**
 * 带降级标识的快照与内存缓存（AC-3③ / AC-9①；语义规格 §8）。
 * SDK 不落盘任何数据——缓存即内存快照，进程重启即重建。
 */

/** 带降级标识的快照（degraded=true 表示命中陈旧缓存）。 */
export interface Snapshot<T> {
  data: T;
  degraded: boolean;
  fetchedAtMs: number;
}

/** 当前毫秒时间戳。 */
export function nowMs(): number {
  return Date.now();
}

/** 单条目缓存。 */
export interface CachedEntry<T> {
  data: T;
  fetchedAtMs: number;
}

/** 线程安全（单线程事件循环）快照缓存（per service 键）。 */
export class SnapshotCache<T> {
  private readonly entries = new Map<string, CachedEntry<T>>();

  get(key: string): CachedEntry<T> | undefined {
    return this.entries.get(key);
  }

  put(key: string, data: T): void {
    this.entries.set(key, {data, fetchedAtMs: nowMs()});
  }
}
