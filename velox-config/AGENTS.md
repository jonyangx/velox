# AGENTS.md —— velox-config（配置中心）

> 全局上下文见仓库根 `../AGENTS.md`。职责边界权威来源：`../velox-mono/docs/subsystems.md`。

## 定位与边界

服务治理配置与系统配置的**唯一权威存储**（namespace → key → JSON 值），写穿落盘、重启不丢。

**不做**：配置内容校验（消费方负责）、服务发现、加密存储（v0.3+）、配置渲染/模板。

## 关键事实

- 端口 `0.0.0.0:8200`；数据目录 `./data`（物理存储 `data/{namespace}.json`）；
- API（v0.1）：`GET /healthz`、`GET/PUT/DELETE /api/v1/config/{namespace}/{key}`、`GET /api/v1/config/{namespace}`（列举）；namespace 仅允许 `[a-zA-Z0-9_-]`；
- **并发限流（F3 已落地）**：`server.max_concurrent_requests` 默认 10，进程级最大并发处理请求数；满额立即 `429 too_many_requests`（带 `Retry-After: 1`）且无副作用；`/healthz` 豁免；合法域 `1..=U`（U = min(i64::MAX, usize::MAX, Semaphore::MAX_PERMITS)），非法/超界启动 fail-fast（报错含上界 U）；空环境变量不覆盖文件值；改配置须重启；
- 配置：`config/velox-config.toml`，环境变量前缀 `VELOX_CONFIG__`；日志经 velox-log（`logs/velox-config.log`，默认 warn，核验生效需显式 `RUST_LOG=info`）；
- 源码布局：`src/main.rs`（装配）/ `config.rs` / `api.rs` / `store.rs`（落盘存储）/ `limit.rs`（并发闸）/ `error.rs`。

## 项目记忆（截至 2026-11-27，动态信息，过时请更新）

- **`src/limit.rs` 有一处未提交的纯 rustfmt 改动**：原样保留在工作树，**不得混入任何无关提交**（dev-pipeline 工作树纪律）；
- F3 instance-concurrency-limit 终态 **CONDITIONAL-DONE**（05-acceptance CONDITIONAL）：行为证据 7/7 冻结 AC 全满足、无产品缺陷；留痕未闭项 C1（04 报告补终验标记）交上游决策，**不要自行补写**；
- 演进路线：v0.2 长轮询监听 + 版本号/etag → v0.3 加密项、审计日志 → v0.4+ 集群与备份；watch/push 在 registry 侧先行（F2 只做 registry），config 侧监听属后续 feature；
- 在途 F4（velox-log → velox-common）定案前不要自行迁移日志依赖。
