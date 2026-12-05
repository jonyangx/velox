# ADR 0006：velox-mesh 协议插件化与数据面多协议（h2 / h3 / A2A 1.0 / MCP 2026-07-28）

- 状态：已接受
- 日期：2026-12-05
- 决策人：002-pluggable-protocols feature（需求冻结 `velox-mono/docs/specs/002-pluggable-protocols/01-requirements.md`，GATE1 PASS；架构定稿同目录 `02-architecture.md`，F-AA 产出）
- 关联：ADR 0001（workspace 布局）；章程 `memory/constitution.md` §I/§II「v0.x 全部 HTTP + JSON」口径修订（本 ADR 即修订载体，章程文本修订属上游治理动作）；`docs/architecture.md:65` 口径行与 `docs/subsystems.md` velox-mesh 职责表/演进路线的代码工序同步修订；BRD-004 §6 预登记
- 编号说明：按主检出 `docs/adr/` 实际目录顺延取 0006（0005 已被并行 feature mesh-service-protection-observability 占用，GATE1 观察项 N2）

## 背景

velox-mesh 数据面现状是 HTTP/1.1 反向代理：出站经 reqwest（仅 `json` + `rustls-tls` feature，无 http2），响应体整体缓冲（`forward()` 以 `bytes()` 读全量），入站/管理面均 h1。业务诉求（BRD-004）：新增 h2、h3、A2A 1.0、MCP 2026-07-28 协议支持，且「使用插件化思路，对协议可以热插拔」。该诉求与章程「v0.x 全部 HTTP + JSON」口径冲突（BRD §6 预登记须 ADR 修订），且 h3/QUIC 等属新增重型 workspace 依赖（开发规范 1：须在 ADR 说明理由）。Q1–Q9、D-1~D-5 已全部裁决闭合（见 01-requirements §7）。

## 决策（D1～D8）

| # | 定案 |
|---|------|
| D1 | **插件形态 = 编译期注册 + 运行时状态机启停**：插件工厂清单随二进制编译，运行时经 `PluginRegistry` 状态机（Disabled/Enabled/Draining/Failed）启用/停用/卸载，「不停机启停」为热插拔达标线（Q3）。否决 cdylib 动态库（Rust 无稳定插件 ABI、unsafe 面、工具链强耦合）与子进程隔离（IPC + 流序列化成本，01 §9 已声明属范围膨胀）。重开条件：出现不可信/多租户插件诉求时另立 ADR。 |
| D2 | **插件分层**：传输插件（h1/h2/h3，持有 mesh↔上游转发通道与 h2 入站协商）+ 应用协议插件（a2a/mcp，透明代理的分类、守卫与能力标注，**零协议语义增值、零协议 SDK 依赖**——A2A/MCP/gRPC 均不需要官方 SDK，mesh 不解析其业务语义）。既有 h1 代理表述为第一个内置插件（C1），管理面与其他协议插件同构呈现。 |
| D3 | **口径修订**：「v0.x 全部 HTTP + JSON」修订为——**数据面**承载多协议（h1/h2/h3 传输 + A2A 1.0 / MCP 2026-07-28 透明代理）；**管理面（:8101）与控制面（velox-registry/velox-config 对外 API）保持 HTTP + JSON 不变**（BRD §4 范围外 5）。`docs/architecture.md:65` 与 `docs/subsystems.md` 的修订在代码工序（F-DA）首步提交，先文档后代码（Q9/章程纪律）。 |
| D4 | **转发流式化**：响应体一律流式回吐（废除 `bytes()` 全量缓冲，NFR-1）；超时口径按 D-4 裁决——请求级判别为流式（gRPC content-type / `Accept: text/event-stream`）改用空闲超时（默认 60s，可配），普通请求维持既有总超时（默认 30s）。既有 h1 出站 client 与其超时语义**原样保留**（零回归底线 FR-13）。 |
| D5 | **h2（RFC 9113）**：出站用 hyper-util client（http2 prior-knowledge，保留响应 trailers——gRPC `grpc-status` 透传必需，reqwest 不透传 trailers 故不用作出站 h2 栈）；入站交付**明文 h2c prior-knowledge**（hyper-util auto builder，逐连接按 h2 插件状态协商，未启用时对 h2 preface 回稳定错误）；TLS ALPN h2 不交付（Q1，随 mTLS 另行交付，如实标注）。 |
| D6 | **h3（RFC 9114 / QUIC RFC 9000）**：quinn + h3 直连出站客户端（reqwest 无稳定 h3 能力）；上游 h3 端点采用「与 registry TCP 端口号相同的 UDP 端口」约定 + 可配置 QUIC 握手超时（默认 5s），失败回退链 **h3→h2→h1**（仅连接建立期失败回退，请求已发出后不重放）；对端 h3 握手失败按端点负缓存（60s）避免逐请求重试开销；h3 入站不交付（管理面如实标注 `not_delivered`，AC-4）。registry 不含协议元数据，alt-svc/registry 协议字段列为后置演进。 |
| D7 | **依赖变更（全部声明于根 Cargo.toml `[workspace.dependencies]`）**：修改 `reqwest` features（+`http2`、+`stream`，增量不改变既有行为）；新增 `hyper`、`hyper-util`（hyper 已为 axum 传递依赖，显式化用于 h2 出站栈与入站逐连接协商）、`quinn`、`h3`、`h3-quinn`（QUIC/h3 出站，Cargo.lock 已有 quinn 0.11.12 传递存在转直接）、`rustls`、`webpki-roots`、`rustls-pemfile`（h3 强制 TLS 1.3 的客户端配置与信任锚，默认 webpki-roots、可配 PEM 根证书路径，不引入密钥类敏感项）；velox-mesh dev-dependencies 新增 `rcgen`（测试期运行生成自签证书，产物不入库）。理由：h3/QUIC 为协议矩阵 R2 必需；hyper 栈为流式 + trailers 保真 + 入站 h2c 的最小实现路径；**不引入** tonic/grpc、A2A、MCP 任何 SDK（D2）。crypto provider 统一选 ring 系，避免 aws-lc-rs 的 cmake 构建依赖（具体 feature 名以施工期解析版本文档为准，Cargo.lock 固化）。 |
| D8 | **失败隔离与生命周期**：进程内隔离——插件调用点 `catch_unwind` + tokio task 边界监控，workspace 保持 panic=unwind（禁用 `panic="abort"`），达到 Q8 底线「panic 不致进程退出 + 错误可编程」；插件崩溃置 `failed`（管理面可见），仅手动重新启用、不自动重载（D-3）；drain 窗口默认 30s 可配（D-1），停用即拒新请求（稳定错误码）、存量流排空、窗口为硬上界；运行时启停触发通道 = 管理面 API `POST /api/v1/mesh/plugins/{name}/enable|disable`（D-2），本地 TOML 声明初始启用集合，重启后以 TOML 为准（运行时操作不持久化）。**（GATE2 R1 补录）**C4「版本由配置声明」在本形态下落地为 `[plugins.versions]` 可选期望版本映射：启动期与编译期 `PluginMeta.spec_version` 精确比对、失配 fail-fast 带信息；缺省不声明 = 不校验（等价现状）；实际运行版本由编译期锚定并经管理面呈现（AC-12）——详见 02-architecture §4.8。 |

## 备选已否决

1. **cdylib 动态库插件（libloading）**：无稳定 Rust 插件 ABI，跨版本加载即 UB；unsafe 面、热升级安全性、符号版本管理成本远超收益；与工具链锁定纪律冲突。
2. **子进程插件隔离**：进程级隔离最强，但需自定义 IPC 协议 + 流式数据跨进程序列化，生命周期/降级复杂度翻倍；FR-10 仅要求 panic 级隔离；01 §9 已声明引入即范围膨胀须重开风险评估。
3. **reqwest 承载 h2/h3 出站**：reqwest `bytes_stream` 不透传 trailers（gRPC 语义断裂），且无稳定 http3 能力；h2 改 hyper-util、h3 改 quinn+h3。
4. **延迟交付入站 h2c**：AC-4 允许，但成本仅一个逐连接协商循环（约百行），且消解 AC-2「以 h2 发起」的双向歧义，收益/成本比高，故交付；入站 h3 因 loopback UDP 收益存疑（Q2）不交付。
5. **velox-config 中心化下发插件配置**：Q6 裁决后置演进，需另立 ADR，不在本期。
6. **引入 A2A/MCP/tonic 官方 SDK**：mesh 为透明代理，不实现协议语义层（FR-5/FR-6），SDK 徒增重型依赖与漂移风险。

## 后果

- 正面：mesh 核心收敛为协议无关转发骨架（路由/发现/LB/超时/观测），协议能力可独立启停升级；流式转发使 SSE/gRPC/A2A/MCP 流量可用；依赖面最小化（协议 SDK 零引入）；管理面/控制面口径不变，既有部署零迁移。
- 负面/取舍：编译期注册意味着「新协议代码」仍需随版本发布二进制，运行时「接入」= 启用已编译插件（C2 达标线口径，Q3）；h3 上游端口依赖同端口约定（registry 协议元数据后置）；h3 v1 无连接池与会话恢复（0-RTT 收益受限）；入站 h2 逐连接协商引入一条自定义 accept 循环（替代 `axum::serve`，行为对 h1 等价）。
- 中立：插件运行时状态不持久化（重启以 TOML 声明收敛）；探测（001）语义仅绑 h1 骨架不变（D-5）。

## 参考

- 需求：`velox-mono/docs/specs/002-pluggable-protocols/01-requirements.md`（冻结，13 FR / 13 AC / 5 NFR，D-1~D-5 裁决）
- 架构：`velox-mono/docs/specs/002-pluggable-protocols/02-architecture.md`（F-AA 产出，含全部实现细节）
- 权威输入：`docs/brd/004-pluggable-protocols.md`（§2 矩阵、§3 语义、§6 治理冲突预登记）
- 前置决策：ADR 0001（workspace 布局，依赖声明纪律）；开发规范 1（依赖只入 `[workspace.dependencies]`）
