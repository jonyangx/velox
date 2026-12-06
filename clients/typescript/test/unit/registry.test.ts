/** 注册生命周期（S1/S11/AC-2/AC-15 口径；mock HTTP 服务）。 */
import test from "node:test";
import assert from "node:assert/strict";
import {TestServer, waitFor} from "./helpers.js";
import {
  VeloxClient,
  createClient,
  VeloxError,
  ErrorKind,
  ClientEvent,
  registerRequest,
  DeregisterOutcome,
  type RetryPolicy,
} from "../../src/index.js";

const fastRead: RetryPolicy = {maxAttempts: 1, baseDelayMs: 1, maxDelayMs: 2, jitter: false};

interface MockOpts {
  failBeats?: number;
  failDel?: boolean;
}

/** 基础 mock：POST 注册 → id-1；PUT 心跳（前 failBeats 次 404）；DELETE 注销（failDel 时 500）。 */
async function registryMock(opts: MockOpts = {}): Promise<{
  srv: TestServer;
  beats: () => number;
  deletes: () => number;
}> {
  const srv = await TestServer.start();
  let beats = 0;
  let deletes = 0;
  srv.route("/api/v1/registry/services/demo/instances", (_q, res) => {
    srv.json(res, 200, `{"id":"id-1"}`);
  });
  srv.route("/api/v1/registry/services/demo/instances/id-1", (_q, res) => {
    if (opts.failDel) {
      srv.json(res, 500, `{"code":"persist_failed","message":"down"}`);
    } else {
      deletes++;
      srv.json(res, 200, `{"ok":true}`);
    }
  });
  srv.route("/api/v1/registry/services/demo/instances/id-1/heartbeat", (_q, res) => {
    beats++;
    if (beats <= (opts.failBeats ?? 0)) {
      srv.json(res, 404, `{"code":"instance_not_found","message":"expired"}`);
    } else {
      srv.json(res, 200, `{"ok":true}`);
    }
  });
  return {srv, beats: () => beats, deletes: () => deletes};
}

async function client(srv: TestServer): Promise<VeloxClient> {
  return createClient({registryEndpoint: srv.baseUrl, retryRead: fastRead});
}

test("S1③/S11① 注册 → 注销 → 幂等注销不发请求", async () => {
  const {srv, deletes} = await registryMock();
  const c = await client(srv);
  try {
    const h = await c.register(registerRequest("demo", "127.0.0.1", 9100));
    assert.equal(h.id, "id-1");
    assert.equal(h.service, "demo");
    assert.equal(await c.deregister(h), DeregisterOutcome.Deregistered);
    assert.equal(h.isDeregistered(), true);
    assert.equal(await c.deregister(h), DeregisterOutcome.AlreadyDeregistered);
    assert.equal(deletes(), 1, "本地已注销直接返回，不发请求");
  } finally {
    await c.close();
    await srv.close();
  }
});

test("服务端 404 instance_not_found 亦映射为已注销（§3.1①）", async () => {
  const srv = await TestServer.start();
  try {
    srv.route("/api/v1/registry/services/demo/instances", (_q, res) => {
      srv.json(res, 200, `{"id":"id-1"}`);
    });
    srv.route("/api/v1/registry/services/demo/instances/id-1", (_q, res) => {
      srv.json(res, 404, `{"code":"instance_not_found","message":"expired"}`);
    });
    const c = await client(srv);
    try {
      const h = await c.register(registerRequest("demo", "127.0.0.1", 9100));
      assert.equal(await c.deregister(h), DeregisterOutcome.AlreadyDeregistered);
    } finally {
      await c.close();
    }
  } finally {
    await srv.close();
  }
});

test("注销失败不吞错，允许显式重试（幂等语义）", async () => {
  const {srv} = await registryMock({failDel: true});
  const c = await client(srv);
  try {
    const h = await c.register(registerRequest("demo", "127.0.0.1", 9100));
    await assert.rejects(c.deregister(h), (err: unknown) => err instanceof VeloxError);
    assert.equal(h.isDeregistered(), false, "失败后复位标记允许显式重试");
  } finally {
    await c.close();
    await srv.close();
  }
});

test("S1②/AC-2⑤ 心跳间隔默认 ttl/3、可显式覆盖；注销后停止", async () => {
  const {srv, beats, deletes} = await registryMock();
  const c = await client(srv);
  try {
    const h = await c.register(registerRequest("demo", "127.0.0.1", 9100));
    const ctl = h.heartbeatControl();
    assert.equal(ctl.intervalSecs(), 10, "默认 ttl/3");
    ctl.setIntervalSecs(1); // 立即生效于下一轮（Q5）
    assert.equal(ctl.intervalSecs(), 1);
    await waitFor(() => beats() >= 2, 3000);
    const before = beats();
    await c.deregister(h);
    await new Promise((r) => setTimeout(r, 1400));
    assert.equal(beats(), before, "注销后心跳停止");
    assert.equal(deletes(), 1);
  } finally {
    await c.close();
    await srv.close();
  }
});

test("Q5 启停句柄 pause/resume", async () => {
  const {srv, beats} = await registryMock();
  const c = await client(srv);
  try {
    const h = await c.register(registerRequest("demo", "127.0.0.1", 9100));
    const ctl = h.heartbeatControl();
    ctl.setIntervalSecs(1);
    await waitFor(() => beats() >= 1, 2500);
    ctl.pause();
    assert.equal(ctl.isPaused(), true);
    await new Promise((r) => setTimeout(r, 1500));
    const pausedAt = beats();
    assert.ok(pausedAt < 3, `暂停应基本停跳（在途一次不受影响），got ${pausedAt}`);
    ctl.resume();
    await waitFor(() => beats() >= pausedAt + 1, 2500);
  } finally {
    await c.close();
    await srv.close();
  }
});

test("§3.1③ 404 → 任务停止 + E3 终态", async () => {
  const {srv, beats} = await registryMock({failBeats: 1});
  const c = await client(srv);
  try {
    const events: string[] = [];
    c.setLogger({event: (e, detail) => events.push(`${e}:${detail}`)});
    const h = await c.register(registerRequest("demo", "127.0.0.1", 9100));
    h.heartbeatControl().setIntervalSecs(1);
    await waitFor(() => events.some((e) => e.startsWith("E3_heartbeat_failed_backoff:terminal")), 3000);
    await new Promise((r) => setTimeout(r, 1300));
    assert.equal(beats(), 1, "404 终态后任务停止");
  } finally {
    await c.close();
    await srv.close();
  }
});

test("S2/AC-2④⑤ 连续失败快速重试，恢复发 E6", async () => {
  const srv = await TestServer.start();
  try {
    let beats = 0;
    srv.route("/api/v1/registry/services/demo/instances", (_q, res) => {
      srv.json(res, 200, `{"id":"id-1"}`);
    });
    srv.route("/api/v1/registry/services/demo/instances/id-1/heartbeat", (_q, res) => {
      beats++;
      if (beats <= 2) {
        srv.json(res, 500, `{"code":"persist_failed","message":"down"}`);
      } else {
        srv.json(res, 200, `{"ok":true}`);
      }
    });
    const c = await client(srv);
    try {
      const events: string[] = [];
      c.setLogger({event: (e) => events.push(e)});
      const h = await c.register(registerRequest("demo", "127.0.0.1", 9100));
      h.heartbeatControl().setIntervalSecs(1);
      await waitFor(() => events.includes(ClientEvent.ResumedRenewal), 5000);
      assert.ok(events.includes(ClientEvent.HeartbeatFailedBackoff));
    } finally {
      await c.close();
    }
  } finally {
    await srv.close();
  }
});

test("Close 兜底注销仍注册实例并发 E7", async () => {
  const {srv, deletes} = await registryMock();
  const c = await client(srv);
  const events: string[] = [];
  c.setLogger({event: (e) => events.push(e)});
  await c.register(registerRequest("demo", "127.0.0.1", 9100));
  await c.close();
  assert.equal(deletes(), 1, "close 兜底注销 1 次");
  assert.ok(events.includes(ClientEvent.AutoDeregisterTriggered), events.join(","));
  await srv.close();
});

test("S11② 重复 register = 新实例", async () => {
  const srv = await TestServer.start();
  try {
    let n = 0;
    srv.route("/api/v1/registry/services/demo/instances", (_q, res) => {
      n++;
      srv.json(res, 200, `{"id":"id-${n}"}`);
    });
    const c = await client(srv);
    try {
      const h1 = await c.register(registerRequest("demo", "127.0.0.1", 9100));
      const h2 = await c.register(registerRequest("demo", "127.0.0.1", 9100));
      assert.notEqual(h1.id, h2.id, "重复 register 必须创建新实例");
    } finally {
      await c.close();
    }
  } finally {
    await srv.close();
  }
});

test("调用期参数校验（空 service → InvalidParameter）", async () => {
  const srv = await TestServer.start();
  const c = await client(srv);
  try {
    await assert.rejects(
      c.register(registerRequest(" ", "127.0.0.1", 9100)),
      (err: unknown) => {
        const ve = err as VeloxError;
        return ve instanceof VeloxError && ve.kind === ErrorKind.InvalidParameter;
      },
    );
  } finally {
    await c.close();
    await srv.close();
  }
});
