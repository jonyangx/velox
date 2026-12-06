// npx tsx examples/basic.ts（或编译后 node dist/examples/basic.js）
// 最小可运行示例（FR-12）：注册 → 观察 ≥1 心跳 → 经 mesh 调用 → graceful 注销。
import {createClient, installExitHooks, registerRequest} from "../src/index.js";

async function main(): Promise<void> {
  const client = createClient({
    registryEndpoint: "http://127.0.0.1:8300", // 或环境变量 VELOX_CLIENT__REGISTRY_ENDPOINT
    meshEndpoint: "http://127.0.0.1:8100",
  });
  installExitHooks(client); // SIGINT/SIGTERM → close → exit（兜底；显式 deregister 是主 API）

  // 注册（SDK 内置心跳任务，间隔默认 ttl/3 = 10s）
  const handle = await client.register(
    registerRequest("demo-consumer-ts", "127.0.0.1", 9240),
  );
  console.log(`registered: id=${handle.id}（心跳 ttl/3 默认 10s）`);
  await new Promise((r) => setTimeout(r, 11000)); // 观察 ≥1 心跳周期

  // 经 mesh 服务名调用（非 2xx 归结构化错误）
  try {
    const resp = await client.invoke({service: "demo-provider", path: "greeting"});
    console.log(`mesh invoke: status=${resp.status} body=${resp.text}`);
  } catch (err) {
    console.log(`mesh invoke failed: ${String(err)}`);
  }

  // graceful 注销 + 关停后台任务
  await client.deregister(handle);
  await client.close();
  console.log("done");
}

void main().catch((err) => {
  console.error(err);
  process.exit(1);
});
