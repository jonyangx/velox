/** 跨语言一致断言场景（S1–S11 可执行子集；cons 门控 = 仅 e2e 脚本执行，gate 不跑）。 */
import test from "node:test";
import assert from "node:assert/strict";
import {
  VeloxClient,
  VeloxError,
  ErrorKind,
  DeregisterOutcome,
  createClient,
  registerRequest,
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

/** BUG-3：S1③ 注销无残留——registry 在服务最后一个实例注销后删除服务条目（既有语义），
 * 404 service_not_found 与空列表均判通过。 */
async function assertNoResidual(c: VeloxClient, service: string): Promise<void> {
  try {
    const instances = await c.listInstances(service, true);
    assert.equal(instances.length, 0, `注销后残留 ${instances.length} 个实例`);
  } catch (err) {
    const ve = err as VeloxError;
    assert.ok(
      ve instanceof VeloxError && ve.kind === ErrorKind.Api && ve.code === "service_not_found",
      `注销后复查出现非预期错误：${String(err)}`,
    );
  }
}

/** BUG-4：S3 收尾清理（服务条目清理 404 容忍，语义同 S1③）。 */
async function cleanupHandle(h: {id: string; deregister: () => Promise<unknown>}):
    Promise<void> {
  try {
    await h.deregister();
  } catch (err) {
    const ve = err as VeloxError;
    assert.ok(
      ve instanceof VeloxError && ve.kind === ErrorKind.Api && ve.code === "service_not_found",
      `清理注销出现非预期错误：${String(err)}`,
    );
  }
}

test("S1 生命周期：register 可见 → ≥2 心跳周期 → graceful deregister 无残留", async () => {
  await withCore(async (c) => {
    const h = await c.register(registerRequest("cons-ts-svc", "127.0.0.1", 9230));
    assert.equal((await c.listInstances("cons-ts-svc", true)).length, 1);
    await new Promise((r) => setTimeout(r, 4500)); // ≥2 心跳周期（间隔 2s）
    const instances = await c.listInstances("cons-ts-svc", true);
    assert.equal(instances.length, 1);
    assert.equal(instances[0].healthy, true);
    assert.equal(await c.deregister(h), DeregisterOutcome.Deregistered);
    await new Promise((r) => setTimeout(r, 200));
    await assertNoResidual(c, "cons-ts-svc");
  });
});

test("S3 发现过滤：自带夹具（2 服务 3 实例）→ 服务列表/healthy 过滤正确", async () => {
  await withCore(async (c) => {
    // BUG-4 修复：S3 自备夹具，不依赖 S1 注册残留。静态实例的「不健康」收敛由 registry
    // TTL 决定，测试窗口内只断言确定性关系（healthy ⊆ 全量、维持心跳实例必在 healthy）。
    const kept = await c.register(registerRequest("cons-ts-svc-a", "127.0.0.1", 9321));
    const stale = await c.register(registerRequest("cons-ts-svc-a", "127.0.0.1", 9322));
    const svcB = await c.register(registerRequest("cons-ts-svc-b", "127.0.0.1", 9323));
    try {
      const services = await c.listServices();
      assert.ok(services.includes("cons-ts-svc-a"), `service list missing svc-a: ${services}`);
      assert.ok(services.includes("cons-ts-svc-b"), `service list missing svc-b: ${services}`);
      const all = await c.listInstances("cons-ts-svc-a", false);
      const ids = new Set(all.map((i) => i.id));
      assert.ok(ids.has(kept.id), `all list missing kept: ${JSON.stringify(all)}`);
      assert.ok(ids.has(stale.id), `all list missing stale: ${JSON.stringify(all)}`);
      const healthy = await c.listInstances("cons-ts-svc-a", true);
      assert.ok(healthy.length <= all.length, "healthy ⊆ 全量");
      for (const i of healthy) {
        assert.equal(i.healthy, true, "healthy 过滤只返回健康实例");
      }
      assert.ok(
        healthy.some((i) => i.id === kept.id),
        `维持心跳实例必在 healthy 列表：${JSON.stringify(healthy)}`,
      );
    } finally {
      await cleanupHandle(kept);
      await cleanupHandle(stale);
      await cleanupHandle(svcB);
    }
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

test("S7 mesh 调用：服务名调用 2xx（完整相对路径，provider 路由 /api/v1/greeting/{name}）",
    async () => {
  await withCore(async (c) => {
    const resp = await c.invoke({service: "demo-provider", path: "api/v1/greeting/velox"});
    assert.equal(resp.status, 200);
  });
});

test("S8 错误归一：稳定 code 透传可分支（对核心真实 404）", async () => {
  await withCore(async (c) => {
    await assert.rejects(c.listInstances("no-such-service-cons", true), (err: unknown) => {
      const ve = err as VeloxError;
      return ve instanceof VeloxError && ve.kind === ErrorKind.Api &&
        ve.code === "service_not_found";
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
