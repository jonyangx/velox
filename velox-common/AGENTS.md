# AGENTS.md —— velox-common（通用基础库）

> 全局上下文见仓库根 `../AGENTS.md`。决策权威来源：`../velox-mono/docs/adr/0003-log-to-common.md`（组件化重构定案）与 `../velox-mono/docs/adr/0002-log-rotation.md`（rotate 设计 D1~D8 全部有效，仅 crate 归属随 F4 变更）；需求/架构工件：`../velox-mono/docs/specs/log-to-common/`（05-acceptance PASS）。

## 定位

workspace 共享 path 依赖（**非运行时子系统，不是第六个子系统**）：velox 通用基础库。本期仅含 **log 组件**（`src/log/`，原 velox-log 全量迁入，能力与行为不回退）；后续公共组件以 `src/<component>/mod.rs` 平级挂入，顶层按需再导出（见 `src/lib.rs`）。五个运行时二进制（mesh/config/registry/demo-provider/demo-consumer）统一经 `velox_common::init(...)` 初始化日志。

## log 组件职责四件（见 `src/log/mod.rs` 模块注释）

1. **等级链**（`filter.rs`）：`RUST_LOG`（非空，完整 EnvFilter 语法）> `VELOX_<CRATE>__LOG__LEVEL`（已设置即生效，含空串=非法；严格白名单：裸六等级或 `target=level`）> 文件 `[log].level`（显式才生效）> 内置 `warn`。先选最高来源、只校验生效字符串；生效解析失败 fail-fast 不回退（错误含实际值与精确来源）；**调级须重启**；
2. **大小轮转**（`rotate.rs`）：固定三文件 `<包名>.log / .log.1 / .log.2`，单文件硬字节上限 M=200 MiB、含活跃共 3 份（总预算 600 MiB/进程）、**0 超限容差**；超长单事件截断在 R=min(M, 64 KiB)（UTF-8 完整前缀 + ` [truncated]\n`）；启动规范化（接客前）：超限文件 `set_len(M)` 截断 WARN、遗留精确副本删除；正常旧文件续写不清空；
3. **异步落盘**（`bounded.rs` + tracing-appender 0.2.4）：lossy 队列 1024 条不阻塞数据面；文件 IO 全在 appender 专用线程；init 经 `spawn_blocking`；关停 = 广播 → 等 producer → 释放 LogGuard（握手有界 100ms/1000ms）→ 尽力排空；
4. **无反馈报告**（`report.rs`）：轮转/删除/截断/IO → stderr 直达 + 固定原子计数，按类别限频 60s；**不调用 tracing、不回流队列、不写本地文件**（无自激轮转回边）。

## 硬性约束（改代码前自查）

- **生产不开放轮转参数**（RQ-1）：`RotationLimits::injected`（max_bytes ≥ 32、keep 固定 3）仅库内测试使用；M/KEEP/归档命名是内部常量；
- 依赖版本锁定：`tracing-appender = "=0.2.4"`（default-features = false）、time 已 `--precise 0.3.36` 固定；升级须重新评审（ADR-0002 依赖节，CI/build 用 `--locked`）；MSRV 1.80 已验证；
- 全库禁 ANSI 进文件侧；禁 native-tls 类依赖（纯 Rust）；
- 单元测试在 `src/log/` 同文件 `#[cfg(test)]` / `tests.rs`，覆盖轮转链失败状态机（逐 phase 推进、written None=未知）、dev/ino/nlink 身份检查、短写/Interrupted 恢复等故障语义 —— **改 rotate/bounded 前先读对应测试理解契约**。

## 五包接入方式

- 各包 `Cargo.toml`：`velox-common.workspace = true`；代码经 lib.rs 顶层再导出使用（`use velox_common::{init, LogConfig, ...}`），环境变量契约不变（`VELOX_<CRATE>__LOG__DIR` / `__LOG__LEVEL`）；
- 新增公共组件时平级挂 `src/<component>/`，勿把组件代码写进 `src/log/`（边界见 ADR 0003）。

## 项目记忆（截至 2026-11-27，动态信息，过时请更新）

- F4 log-to-common 终态 **DONE**（05-acceptance PASS）：重构主实现 `ce84974`（velox-log → velox-common，log 降格为组件；五包接入点机械替换、28 例随迁测试全绿、行为零回退）；工件五件套 + 两评审随 `ccfdf75`/`63c79b8` 入库；
- F1 addlog 历史终态 **DONE**（05-acceptance PASS）：rotate 能力原始验收（主实现 `a5b75e5`，测试资产修复 `4b68ebf`：活体夹具 O_NONBLOCK 空读与子进程孤儿泄漏）；
- 范围外遗留（F1 验收留痕，交上游）：TC-24/25 尽力语义预算、TC-21④ run.sh 失败文案未显式提 stderr、TC-20 core 三件套 started 行无 config 路径 —— 勿顺手"修复"。
