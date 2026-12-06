package org.velox.client.registry;

import org.velox.client.ClientLogger;
import org.velox.client.HeaderInjector;
import org.velox.client.VeloxClient;
import org.velox.client.VeloxError;
import java.util.concurrent.atomic.AtomicBoolean;

/** 注册生命周期（FR-2/AC-2；语义规格 §3 冻结口径）：register → 内置心跳 → graceful deregister。 */
public final class Lifecycle {

  private Lifecycle() {}

  /** 心跳任务共享状态（pause/resume/set_interval 立即生效于下一轮；monitor 保护）。 */
  public static final class HeartbeatState {
    private boolean paused = false;
    private long intervalMs;
    private long epoch = 0; // 状态变更代数：任何 setter 递增，打断 awaitInterval

    synchronized boolean isPaused() { return paused; }

    synchronized long epoch() { return epoch; }

    synchronized void setPaused(boolean v) {
      paused = v;
      epoch++;
      notifyAll();
    }

    synchronized long intervalMs() { return intervalMs; }

    synchronized void setIntervalSecs(long secs) {
      if (secs >= 1) {
        intervalMs = secs * 1000;
        epoch++;
        notifyAll();
      }
    }

    /** 等待至间隔到点或状态变更（返回 false = 状态变更/停止，需重读状态）。 */
    synchronized boolean awaitInterval(long ms, StoppedFlag flag, long expectedEpoch) {
      long deadline = System.currentTimeMillis() + ms;
      while (!flag.stopped && System.currentTimeMillis() < deadline) {
        if (epoch != expectedEpoch) {
          return false; // 状态变更（set_interval/pause/resume）→ 下一轮重读状态
        }
        long remain = deadline - System.currentTimeMillis();
        try {
          wait(Math.max(remain, 1));
        } catch (InterruptedException e) {
          Thread.currentThread().interrupt();
          return false;
        }
      }
      return !flag.stopped;
    }

    synchronized void awaitUnpause(StoppedFlag flag) {
      while (paused && !flag.stopped && !Thread.currentThread().isInterrupted()) {
        try {
          wait(200);
        } catch (InterruptedException e) {
          Thread.currentThread().interrupt();
          return;
        }
      }
    }
  }

  /** 停止标记（deregister/close 置位）。 */
  static final class StoppedFlag {
    volatile boolean stopped = false;
  }

  /** 心跳启停句柄（Q5）。 */
  public static final class HeartbeatControl {
    private final HeartbeatState state;

    HeartbeatControl(HeartbeatState state) {
      this.state = state;
    }

    /** 暂停心跳（已在途一次不受影响，下一轮起生效）。 */
    public void pause() { state.setPaused(true); }

    /** 恢复心跳。 */
    public void resume() { state.setPaused(false); }

    /** 设置心跳间隔秒（立即生效于下一轮；<1 忽略）。 */
    public void setIntervalSecs(long secs) { state.setIntervalSecs(secs); }

    /** 当前生效的心跳间隔秒。 */
    public long intervalSecs() { return state.intervalMs() / 1000; }

    /** 是否暂停中。 */
    public boolean isPaused() { return state.isPaused(); }
  }

  /** 已注册实例句柄：id()/heartbeatControl()；显式 deregister 是主 API（Q6 口径）。 */
  public static final class InstanceHandle {
    private final VeloxClient client;
    private final String id;
    private final String service;
    private final HeartbeatState state;
    private final StoppedFlag stoppedFlag = new StoppedFlag();
    private final Thread heartbeatThread;
    private final AtomicBoolean deregistered = new AtomicBoolean(false);

    private InstanceHandle(VeloxClient client, String id, String service) {
      this.client = client;
      this.id = id;
      this.service = service;
      this.state = new HeartbeatState();
      this.state.setIntervalSecs(client.settings().heartbeatIntervalSecs);
      this.heartbeatThread = VeloxClient.daemonThread(
          "velox-heartbeat-" + service + "-" + id, () -> heartbeatLoop(client, this));
      client.registerBackgroundThread(heartbeatThread);
      heartbeatThread.start();
    }

    /** SPI：构造并启动心跳任务（VeloxClient.register 专用入口）。 */
    public static InstanceHandle startHandle(VeloxClient client, String id, String service) {
      return new InstanceHandle(client, id, service);
    }

    /** 实例标识（UUID 字符串形态）。 */
    public String id() { return id; }

    /** 所属服务名。 */
    public String service() { return service; }

    /** 心跳启停句柄。 */
    public HeartbeatControl heartbeatControl() { return new HeartbeatControl(state); }

    /** 是否已注销（幂等判定）。 */
    public boolean isDeregistered() { return deregistered.get(); }

    /** 标记 close 兜底路径：避免与显式注销并发重复请求；false = 已注销。 */
    public boolean markAutoDeregistering() {
      return deregistered.compareAndSet(false, true);
    }

    /** 注销（幂等）：本地已注销 / 服务端 404 → ALREADY_DEREGISTERED（语义规格 §3.1①）。 */
    public RegistryTypes.DeregisterOutcome deregister() {
      if (deregistered.getAndSet(true)) {
        return RegistryTypes.DeregisterOutcome.ALREADY_DEREGISTERED;
      }
      stopHeartbeat();
      String url = client.settings().registryEndpoint
          + "/api/v1/registry/services/" + service + "/instances/" + id;
      try {
        client.doOk("DELETE", url, HeaderInjector.InjectTarget.REGISTRY, "deregister",
            client.settings().retryWrite);
        client.untrackLiveHandle(id);
        return RegistryTypes.DeregisterOutcome.DEREGISTERED;
      } catch (VeloxError err) {
        if (err.kind() == VeloxError.Kind.API && "instance_not_found".equals(err.code())) {
          client.untrackLiveHandle(id);
          return RegistryTypes.DeregisterOutcome.ALREADY_DEREGISTERED;
        }
        // 注销失败复位标记，允许显式重试（幂等语义不吞错）。
        deregistered.set(false);
        throw err;
      }
    }

    void stopHeartbeat() {
      stoppedFlag.stopped = true;
      heartbeatThread.interrupt();
    }
  }

  /**
   * 心跳任务（守护线程，每已注册实例 1 个；A7 任务模型）：
   * 间隔默认 ttl/3；失败快速重试（间隔 ≤ 正常间隔）；404 instance_not_found → 停止任务（E3 终态）。
   */
  private static void heartbeatLoop(VeloxClient client, InstanceHandle h) {
    String url = client.settings().registryEndpoint
        + "/api/v1/registry/services/" + h.service + "/instances/" + h.id + "/heartbeat";
    int consecutive = 0;
    while (!h.stoppedFlag.stopped && !client.isClosed() && !Thread.currentThread().isInterrupted()) {
      // 暂停中：等待恢复（状态变更立即生效于下一轮）。
      h.state.awaitUnpause(h.stoppedFlag);
      if (h.stoppedFlag.stopped || client.isClosed() || Thread.currentThread().isInterrupted()) {
        return;
      }
      long intervalMs = Math.max(h.state.intervalMs(), 1000);
      long expectedEpoch = h.state.epoch();
      if (!h.state.awaitInterval(intervalMs, h.stoppedFlag, expectedEpoch)) {
        if (h.stoppedFlag.stopped
            || client.isClosed()
            || Thread.currentThread().isInterrupted()) {
          return;
        }
        continue; // 状态变更：下一轮以新间隔/暂停态重读
      }
      if (h.state.isPaused()) {
        continue;
      }
      // 单次心跳（写策略默认 max_attempts=1；后台任务按退避持续重试，语义规格 §3.1③）。
      try {
        client.doOk("PUT", url, HeaderInjector.InjectTarget.REGISTRY, "heartbeat",
            client.settings().retryWrite);
        if (consecutive > 0) {
          client.emit(ClientLogger.ClientEvent.RESUMED_RENEWAL, "heartbeat recovered");
          consecutive = 0;
        }
      } catch (VeloxError err) {
        if (err.kind() == VeloxError.Kind.API && "instance_not_found".equals(err.code())) {
          client.emit(ClientLogger.ClientEvent.HEARTBEAT_FAILED_BACKOFF,
              "terminal: instance_not_found (task stopped)");
          return;
        }
        consecutive++;
        client.emit(ClientLogger.ClientEvent.HEARTBEAT_FAILED_BACKOFF,
            "consecutive_failures=" + consecutive + " error=" + err.describe());
        // 快速重试模式：退避间隔不超过正常心跳间隔（每 TTL 窗口至少 2 次尝试）。
        long backoffMs = Math.min(client.settings().retryRead.delayMs(consecutive), intervalMs);
        try {
          Thread.sleep(backoffMs);
        } catch (InterruptedException e) {
          Thread.currentThread().interrupt();
          return;
        }
      }
    }
  }
}
