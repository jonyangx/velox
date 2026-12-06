/**
 * registry 契约类型与生命周期（FR-2；语义规格 §3 冻结口径）：
 * register → 内置心跳（TTL/3、失败快速重试、404 停任务）→ graceful deregister。
 */
import {VeloxError} from "./errors.js";
import {ClientEvent} from "./logger.js";
import {InjectTarget} from "./headers.js";
import {delayMs} from "./retry.js";
import type {VeloxClient} from "./client.js";

/** 注册请求（POST /api/v1/registry/services/{name}/instances）。 */
export interface RegisterRequest {
  /** 服务名（URL 路径段）。 */
  service: string;
  /** 通告地址。 */
  address: string;
  /** 通告端口。 */
  port: number;
  /** 自由元数据。 */
  metadata: Record<string, string>;
}

/** 便捷构造（metadata 为空）。 */
export function registerRequest(
  service: string,
  address: string,
  port: number,
): RegisterRequest {
  return {service, address, port, metadata: {}};
}

/** 实例视图（registry 返回，全语言字段一致，snake_case JSON）。 */
export interface InstanceView {
  id: string;
  service: string;
  address: string;
  port: number;
  metadata: Record<string, string>;
  /** 距上次心跳秒数。 */
  seconds_since_heartbeat: number;
  /** TTL 内有心跳。 */
  healthy: boolean;
}

/** watch 长轮询响应（{"index":u64,"services":{...}}）。 */
export interface WatchResponse {
  index: number;
  services: Record<string, InstanceView[]>;
}

/** 注销结果（幂等口径，语义规格 §3.1）。 */
export enum DeregisterOutcome {
  /** 本次调用完成注销。 */
  Deregistered = "deregistered",
  /** 已注销（本地已注销或服务端 404 instance_not_found）。 */
  AlreadyDeregistered = "already_deregistered",
}

/** 心跳任务共享状态（pause/resume/set_interval 立即生效于下一轮）。 */
class HeartbeatState {
  paused = false;
  intervalSecs: number;
  /** 状态变更代数：任何 setter 递增，打断当前等待。 */
  epoch = 0;

  constructor(intervalSecs: number) {
    this.intervalSecs = intervalSecs;
  }

  pause(): void {
    this.paused = true;
    this.epoch++;
  }

  resume(): void {
    this.paused = false;
    this.epoch++;
  }

  setIntervalSecs(secs: number): void {
    if (secs >= 1) {
      this.intervalSecs = secs;
      this.epoch++;
    }
  }
}

/** 心跳启停句柄（Q5）。 */
export class HeartbeatControl {
  constructor(private readonly state: HeartbeatState) {}

  /** 暂停心跳（已在途一次不受影响，下一轮起生效）。 */
  pause(): void {
    this.state.pause();
  }

  /** 恢复心跳。 */
  resume(): void {
    this.state.resume();
  }

  /** 设置心跳间隔秒（立即生效于下一轮；<1 忽略）。 */
  setIntervalSecs(secs: number): void {
    this.state.setIntervalSecs(secs);
  }

  /** 当前生效的心跳间隔秒。 */
  intervalSecs(): number {
    return this.state.intervalSecs;
  }

  /** 是否暂停中。 */
  isPaused(): boolean {
    return this.state.paused;
  }
}

/** 可中断 sleep：等待 ms 或状态 epoch 变更（返回 false = 状态变更/中断）。 */
function sleepOrChange(ms: number, signal: AbortSignal, getEpoch: () => number, epoch: number):
    Promise<boolean> {
  return new Promise((resolve) => {
    if (signal.aborted) {
      resolve(false);
      return;
    }
    let done = false;
    const timer = setTimeout(() => {
      if (done) return;
      done = true;
      signal.removeEventListener("abort", onAbort);
      clearInterval(poller);
      resolve(true);
    }, ms);
    const onAbort = () => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      clearInterval(poller);
      resolve(false);
    };
    // epoch 轮询（事件循环单线程；50ms 粒度即可感知状态变更）
    const poller = setInterval(() => {
      if (!done && getEpoch() !== epoch) {
        done = true;
        clearTimeout(timer);
        clearInterval(poller);
        signal.removeEventListener("abort", onAbort);
        resolve(false);
      }
    }, 50);
    signal.addEventListener("abort", onAbort, {once: true});
  });
}

/** 已注册实例句柄：id / heartbeatControl；显式 deregister 是主 API（Q6 口径）。 */
export class InstanceHandle {
  private readonly state: HeartbeatState;
  private readonly abort: AbortController;
  private deregistered = false;
  /** close 兜底与显式注销的并发保护。 */
  private autoDeregistering = false;

  constructor(
    readonly id: string,
    readonly service: string,
    private readonly client: VeloxClient,
    intervalSecs: number,
  ) {
    this.state = new HeartbeatState(intervalSecs);
    this.abort = new AbortController();
    void this.heartbeatLoop();
  }

  /** 心跳启停句柄。 */
  heartbeatControl(): HeartbeatControl {
    return new HeartbeatControl(this.state);
  }

  /** 是否已注销（幂等判定）。 */
  isDeregistered(): boolean {
    return this.deregistered;
  }

  /** 停止心跳任务（deregister/close 调用）。 */
  stopHeartbeat(): void {
    this.abort.abort();
  }

  /** 注销（幂等）：本地已注销 / 服务端 404 → AlreadyDeregistered（语义规格 §3.1①）。 */
  async deregister(): Promise<DeregisterOutcome> {
    if (this.deregistered) {
      return DeregisterOutcome.AlreadyDeregistered;
    }
    this.deregistered = true;
    this.abort.abort();
    const url = `${this.client.settings.registryEndpoint}/api/v1/registry/services/${this.service}/instances/${this.id}`;
    try {
      await this.client.doOk("DELETE", url, InjectTarget.Registry, "deregister",
          this.client.settings.retryWrite, this.client.masterSignal());
    } catch (err) {
      if (err instanceof VeloxError && err.kind === "api" && err.code === "instance_not_found") {
        this.client.untrackLiveHandle(this.id);
        return DeregisterOutcome.AlreadyDeregistered;
      }
      // 注销失败复位标记，允许显式重试（幂等语义不吞错）。
      this.deregistered = false;
      throw err;
    }
    this.client.untrackLiveHandle(this.id);
    return DeregisterOutcome.Deregistered;
  }

  /** 标记 close 兜底路径：避免与显式注销并发重复请求。 */
  markAutoDeregistering(): boolean {
    if (this.deregistered || this.autoDeregistering) {
      return false;
    }
    this.autoDeregistering = true;
    this.deregistered = true;
    return true;
  }

  /**
   * 心跳任务（register 成功后派生）：间隔默认 ttl/3；失败快速重试（退避 ≤ 正常间隔）；
   * 404 instance_not_found → 停止任务并发 E3 终态。
   */
  private async heartbeatLoop(): Promise<void> {
    const signal = this.abort.signal;
    let consecutive = 0;
    const url = `${this.client.settings.registryEndpoint}/api/v1/registry/services/${this.service}/instances/${this.id}/heartbeat`;
    while (!signal.aborted && !this.client.isClosed()) {
      const intervalMs = Math.max(this.state.intervalSecs, 1) * 1000;
      if (this.state.paused) {
        // 暂停中：等待状态变更/停止。
        const epoch = this.state.epoch;
        await sleepOrChange(50, signal, () => this.state.epoch, epoch);
        continue;
      }
      const epoch = this.state.epoch;
      const completed = await sleepOrChange(intervalMs, signal, () => this.state.epoch, epoch);
      if (!completed) {
        if (signal.aborted || this.client.isClosed()) {
          return;
        }
        continue; // 状态变更：下一轮以新间隔/暂停态重读
      }
      if (this.state.paused) {
        continue;
      }
      // 单次心跳（写策略默认 max_attempts=1；后台任务按退避持续重试）。
      try {
        await this.client.doOk("PUT", url, InjectTarget.Registry, "heartbeat",
            this.client.settings.retryWrite, this.client.masterSignal());
        if (consecutive > 0) {
          this.client.emit(ClientEvent.ResumedRenewal, "heartbeat recovered");
          consecutive = 0;
        }
      } catch (err) {
        if (err instanceof VeloxError && err.kind === "api" && err.code === "instance_not_found") {
          this.client.emit(ClientEvent.HeartbeatFailedBackoff,
              "terminal: instance_not_found (task stopped)");
          return;
        }
        consecutive++;
        const detail = err instanceof VeloxError ? err.describe() : String(err);
        this.client.emit(ClientEvent.HeartbeatFailedBackoff,
            `consecutive_failures=${consecutive} error=${detail}`);
        // 快速重试模式：退避间隔不超过正常心跳间隔（每 TTL 窗口至少 2 次尝试）。
        const backoff = Math.min(
            delayMs(this.client.settings.retryRead, consecutive), intervalMs);
        await sleepMsInterruptible(backoff, signal);
        if (signal.aborted) {
          return;
        }
      }
    }
  }
}

/** 简单可中断 sleep（abort 即中断）。 */
function sleepMsInterruptible(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) {
      resolve();
      return;
    }
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      resolve();
    };
    signal.addEventListener("abort", onAbort, {once: true});
  });
}
