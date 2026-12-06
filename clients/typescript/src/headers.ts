/**
 * 可编程 header 注入点（FR-8/AC-8）：所有出站请求统一经过注入点；默认不注入任何头。
 * 语义规格 §7.1；注入上下文含 target（Registry/Config/Mesh）与操作标识。
 */

/** 出站请求目标分类（覆盖三类调用面）。 */
export enum InjectTarget {
  /** velox-registry（注册/心跳/注销/发现/watch）。 */
  Registry = "registry",
  /** velox-config（配置读取）。 */
  Config = "config",
  /** velox-mesh 数据面（/proxy）。 */
  Mesh = "mesh",
}

/** 注入上下文：target + 操作标识（如 register / heartbeat / get_config）。 */
export interface InjectContext {
  target: InjectTarget;
  operation: string;
}

/** header 注入器（函数类型，惯用形态）：作用于全部出站请求；默认不注入任何头。 */
export type HeaderInjector = (ctx: InjectContext, headers: Record<string, string>) => void;
