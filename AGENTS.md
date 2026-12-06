# AGENTS.md —— velox 工作区

> 本文件只是入口指针。项目全局上下文（子系统总表、常用命令、硬性规范、Git 纪律、项目记忆）的唯一权威来源：**[velox-mono/AGENTS.md](velox-mono/AGENTS.md)**。
>
> 进入任何子系统工作前：先读 `velox-mono/AGENTS.md`，再读目标子目录自己的 `AGENTS.md`。

仓库根 = git 仓库根 = Cargo workspace 根。成员目录：`velox-mesh/`（网关）、`velox-config/`（配置中心）、`velox-registry/`（注册中心）、`velox-demo/`（示例与验收）、`velox-common/`（通用基础库，log 组件：rotate + 等级链）、`velox-client/`（多语言客户端 SDK 参考实现）、`clients/{go,java,typescript,python}/`（非 Rust SDK 源码）、`velox-mono/`（文档中枢，权威文档所在）。
