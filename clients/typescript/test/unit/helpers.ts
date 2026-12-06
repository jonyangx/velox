/** 测试辅助：进程内 mock HTTP 服务（node:http，零额外依赖）。 */
import http from "node:http";
import type {AddressInfo} from "node:net";

export type Handler = (req: http.IncomingMessage, res: http.ServerResponse, body: string) => void;

export class TestServer {
  readonly baseUrl: string;
  readonly requests: string[] = [];
  private readonly routes = new Map<string, Handler>();
  private readonly server: http.Server;

  private constructor(server: http.Server, baseUrl: string) {
    this.server = server;
    this.baseUrl = baseUrl;
    server.on("request", (req, res) => {
      const chunks: Buffer[] = [];
      req.on("data", (c: Buffer) => chunks.push(c));
      req.on("end", () => {
        const body = Buffer.concat(chunks).toString("utf8");
        const query = req.url?.includes("?") ? req.url.slice(req.url.indexOf("?") + 1) : "";
        this.requests.push(`${req.method} ${req.url?.split("?")[0]}${query ? `?${query}` : ""}`);
        const handler = this.routes.get(req.url?.split("?")[0] ?? "");
        if (!handler) {
          this.json(res, 404, `{"code":"service_not_found","message":"no route"}`);
          return;
        }
        try {
          handler(req, res, body);
        } catch (err) {
          this.json(res, 500,
              `{"code":"persist_failed","message":"mock handler error: ${String(err)}"}`);
        }
      });
    });
  }

  static async start(): Promise<TestServer> {
    return new Promise((resolve, reject) => {
      const server = http.createServer();
      server.listen(0, "127.0.0.1", () => {
        const addr = server.address() as AddressInfo;
        resolve(new TestServer(server, `http://127.0.0.1:${addr.port}`));
      });
      server.on("error", reject);
    });
  }

  route(path: string, handler: Handler): this {
    this.routes.set(path, handler);
    return this;
  }

  json(res: http.ServerResponse, status: number, body: string): void {
    res.writeHead(status, {"Content-Type": "application/json"});
    res.end(body);
  }

  /** 挂起响应（模拟长轮询节奏）。 */
  async hang(res: http.ServerResponse, ms: number, body = "{}"): Promise<void> {
    await new Promise((r) => setTimeout(r, ms));
    this.json(res, 200, body);
  }

  header(req: http.IncomingMessage, name: string): string | undefined {
    return req.headers[name.toLowerCase()] as string | undefined;
  }

  countRequests(method: string, path: string): number {
    return this.requests.filter((r) => r.startsWith(`${method} ${path}`)).length;
  }

  clearRequests(): void {
    this.requests.length = 0;
  }

  async close(): Promise<void> {
    return new Promise((resolve) => this.server.close(() => resolve()));
  }
}

/** 轮询等待条件成立（测试辅助）。 */
export async function waitFor(cond: () => boolean, withinMs: number): Promise<void> {
  const deadline = Date.now() + withinMs;
  while (Date.now() < deadline) {
    if (cond()) {
      return;
    }
    await new Promise((r) => setTimeout(r, 20));
  }
  throw new Error(`condition not met within ${withinMs}ms`);
}
