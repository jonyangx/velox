/** 跨语言一致断言场景（S1–S11 可执行子集；cons 门控 = 仅 e2e 脚本执行，gate 不跑）。 */
import test from "node:test";
import assert from "node:assert/strict";
import {
  VeloxClient,
  createClient,
  VeloxError,
  registerRequest,
  DeregisterOutcome,
} from "../../src/index.js";

const envOr = (key: string, def: string): string => process.env[key] || def;

async function coreHealthy(endpoint: string): Promise<boolean> {
  try {
    const resp = await fetch(`${endpoint}/healthz`);
    return resp.status === 200;
  } catch {
    return false;
  }
}

async function withCore(fn: (c: VeloxClient) => Promise<void>): Promise<void> {
  const reg = envOr("VELOX_CONS_REGISTRY", "http://127.0.0.1:8300");
  const cfg = envOr("VELOX_CONS_CONFIG", "http://127.0.0.1:8200");
  const mesh = envOr("VELOX_CONS_MESH", "http://127.0.0.1:8100");
  if (!(await coreHealthy(reg))) {
    // 核心不可达：跳过（e2e.sh 已负责起核心；防御性双保险）。
    console.warn(`SKIP: core not healthy at ${reg}`);
    return;
  }
  const c = createClient({registryEndpoint: reg, configEndpoint: cfg, meshEndpoint: mesh});
  try {
    await fn(c);
  } finally {
    await c.close();
  }
}

test("S1 生命周期：register 可见 → ≥2 心跳周期 → graceful deregister 无残留", async () => {
  await withCore(async (c) => {
    const h = await c.register(
      registerRequest("cons-ts-svc", "127.0.0.1", 9230),
    );
    assert.equal((await c.listInstances("cons-ts-svc", true)).length, 1);
    await new Promise((r) => setTimeout(r, 4500)); // ≥2 心跳周期（间隔 2s）
    const instances = await c.listInstances("cons-ts-svc", true);
    assert.equal(instances.length, 1);
    assert.equal(instances[0].healthy, true);
    assert.equal(await c.deregister(h), DeregisterOutcome.Deregistered);
    await new Promise((r) => setTimeout(r, 200));
    assert.equal((await c.listInstances("cons-ts-svc", true)).length, 0, "注销后无残留");
  });
});

test("S3 发现过滤：healthy 过滤与服务列表一致", async () => {
  await withCore(async (c) => {
    const all = await c.listInstances("cons-ts-svc", false);
    const healthy = await c.listInstances("cons-ts-svc", true);
    assert.ok(healthy.length <= all.length);
    assert.ok((await c.listServices()).includes("cons-ts-svc"));
  });
});

test("S5 watch 四分支：首轮快照回调 + 变更回调", async () => {
  await withCore(async (c) => {
    const got: number[] = [];
    c.watch((e) => got.push(e.index));
    const deadline = Date.now() + 11000;
    while (got.length < 2 && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.ok(got.length >= 2, `watch 回调不足：${got}`);
    assert.ok(got[0] > 0);
  });
});

test("S6 配置读取：ns 整读 + 单键一致（fixture 由 e2e 编排写入）", async () => {
  await withCore(async (c) => {
    const vals = await c.getConfig("cons-fixture");
    const key = await c.getConfigKey("cons-fixture", "greeting");
    assert.equal(vals["greeting"], key);
  });
});

test("S7 mesh 调用：服务名调用 2xx（目标为 demo-provider，由 e2e 编排起）", async () => {
  await withCore(async (c) => {
    const resp = await c.invoke({service: "demo-provider", path: "greeting"});
    assert.equal(resp.status, 200);
  });
});

test("S8 错误归一：稳定 code 透传可分支（对核心真实 404）", async () => {
  await withCore(async (c) => {
    await assert.rejects(c.listInstances("no-such-service-cons", true), (err: unknown) => {
      const ve = err as VeloxError;
      return ve instanceof VeloxError && ve.kind === "api" && ve.code === "service_not_found";
    });
    await assert.rejects(c.getConfig("no-such-ns-cons"), (err: unknown) => {
      const ve = err as VeloxError;
      return ve instanceof VeloxError && ve.code === "config_not_found";
    });
  });
});

test("S11 幂等与边界：重复 deregister 幂等；重复 register 新实例", async () => {
  await withCore(async (c) => {
    const h = await c.register(registerRequest("cons-ts-svc2", "127.0.0.1", 9231));
    assert.equal(await c.deregister(h), DeregisterOutcome.Deregistered);
    assert.equal(await c.deregister(h), DeregisterOutcome.AlreadyDeregistered);
    const h2 = await c.register(registerRequest("cons-ts-svc2", "127.0.0.1", 9231));
    assert.notEqual(h.id, h2.id, "重复 register 必须创建新实例");
    await c.deregister(h2);
  });
});
