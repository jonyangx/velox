package org.velox.client;

import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/**
 * 带降级标识的快照与线程安全缓存（AC-3③ / AC-9①；语义规格 §8）。
 *
 * <p>SDK 不落盘任何数据——缓存即内存快照，进程重启即重建。
 */
public final class Snapshot<T> {

  /** 数据。 */
  public final T data;
  /** 是否降级（命中陈旧缓存）。 */
  public final boolean degraded;
  /** 拉取时间（毫秒时间戳）。 */
  public final long fetchedAtMs;

  public Snapshot(T data, boolean degraded, long fetchedAtMs) {
    this.data = data;
    this.degraded = degraded;
    this.fetchedAtMs = fetchedAtMs;
  }

  /** 当前毫秒时间戳（快照年龄计算）。 */
  public static long nowMs() {
    return System.currentTimeMillis();
  }

  /** 单条目缓存。 */
  /** 单条目缓存。 */
  public static final class CachedEntry<T> {
    /** 缓存数据。 */
    public final T data;
    /** 拉取时刻（毫秒）。 */
    public final long fetchedAtMs;

    /** 构造缓存条目。 */
    public CachedEntry(T data, long fetchedAtMs) {
      this.data = data;
      this.fetchedAtMs = fetchedAtMs;
    }

    /** 距拉取时刻的毫秒年龄（时钟回拨兜底为 0）。 */
    /** 距拉取时刻的毫秒年龄（时钟回拨兜底为 0）。 */
    public long ageMs(long atMs) {
      return Math.max(atMs - fetchedAtMs, 0);
    }
  }

  /** 线程安全快照缓存（per service 键）。 */
  /** 线程安全快照缓存（per service 键）。 */
  public static final class SnapshotCache<T> {
    private final Map<String, CachedEntry<T>> entries = new ConcurrentHashMap<>();

    /** SPI：读取缓存条目。 */
    public CachedEntry<T> get(String key) {
      return entries.get(key);
    }

    /** SPI：写入/更新缓存条目。 */
    public void put(String key, T data) {
      entries.put(key, new CachedEntry<>(data, nowMs()));
    }
  }
}
