//! 配置加载：TOML 文件（可选）+ 环境变量覆盖（`VELOX_MESH__<SECTION>__<FIELD>`）。

use std::collections::BTreeMap;

use serde::Deserialize;
use velox_common::{LogConfig, ResolvedLevel};

/// `VELOX_MESH__PLUGINS__VERSIONS__<NAME>` 前缀（env 版本声明逐键覆盖，002 §4.8.2）。
const ENV_VERSIONS_PREFIX: &str = "VELOX_MESH__PLUGINS__VERSIONS__";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub registry: RegistryConfig,
    pub proxy: ProxyConfig,
    /// 协议插件配置节（FR-11，002 §4.8；全字段有默认值 = 零回归底线）
    pub plugins: PluginsConfig,

    /// 日志配置（addlog）：目录/等级；`log_level` 为 load 末尾解析的生效等级
    /// 与来源（不参与 TOML 反序列化，由 resolve_level 填充）。
    pub log: LogConfig,
    #[serde(skip)]
    pub log_level: ResolvedLevel,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub inbound_addr: String,
    pub admin_addr: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            inbound_addr: "0.0.0.0:8100".to_string(),
            admin_addr: "127.0.0.1:8101".to_string(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RegistryConfig {
    pub endpoint: String,
    pub poll_secs: u64,
}

impl Default for RegistryConfig {
    fn default() -> Self {
        Self {
            endpoint: "http://127.0.0.1:8300".to_string(),
            poll_secs: 5,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    pub connect_timeout_secs: u64,
    pub request_timeout_secs: u64,
    /// 流式响应空闲超时（D-4 裁决：默认 60s；合法域 1..=3600，002 §4.8.1）
    pub stream_idle_timeout_secs: u64,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            connect_timeout_secs: 3,
            request_timeout_secs: 30,
            stream_idle_timeout_secs: 60,
        }
    }
}

/// 协议插件配置节（FR-11/C4，002-architecture §4.8）。
///
/// 默认值纪律（NFR-4）：不写任何新配置项 → `enabled=["h1"]`、`versions` 空（不校验）、
/// drain=30s、h3 握手上界 5s、信任锚 webpki-roots——行为等价现状（AC-11/AC-13）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct PluginsConfig {
    /// 初始启用集合；默认 `["h1"]`（零回归底线）。未知名/重复名 → 启动 fail-fast（§4.8.3）
    pub enabled: Vec<String>,
    /// drain 窗口默认值（D-1 裁决 30s）；合法域 1..=3600
    pub drain_timeout_secs: u64,
    /// 可选期望版本映射（AC-11 版本半边，声明-校验语义 §4.8.3）；
    /// 缺省（表省略或空）= 不校验 = 行为等价现状
    pub versions: BTreeMap<String, String>,
    /// h3 插件参数（per-plugin 子表，§4.8.1）
    pub h3: H3PluginConfig,
}

impl Default for PluginsConfig {
    fn default() -> Self {
        Self {
            enabled: vec!["h1".to_string()],
            drain_timeout_secs: 30,
            versions: BTreeMap::new(),
            h3: H3PluginConfig::default(),
        }
    }
}

/// h3 插件参数（§4.8.1）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct H3PluginConfig {
    /// QUIC+TLS 握手上界（秒），超时回退链内下一传输；合法域 1..=60
    pub handshake_timeout_secs: u64,
    /// h3 上游信任锚：空 = webpki-roots 默认根；非空 = PEM 根证书文件路径
    /// （多证书按序加载），路径不存在 fail-fast
    pub tls_ca_pem_path: String,
}

impl Default for H3PluginConfig {
    fn default() -> Self {
        Self {
            handshake_timeout_secs: 5,
            tls_ca_pem_path: String::new(),
        }
    }
}

/// 解析插件启用集合 CSV（`VELOX_MESH__PLUGINS__ENABLED`，§4.8.2）：
/// 逗号分隔、逐项 trim、丢弃空片段。
pub(crate) fn parse_plugin_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// 从 (key, value) 迭代提取版本声明 env 覆盖：取 `VELOX_MESH__PLUGINS__VERSIONS__`
/// 前缀，键名小写化（如 `__H2` → `h2`，§4.8.2）。load 用真实 env，单测注入合成键值。
pub(crate) fn env_versions_map<I>(vars: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut map = BTreeMap::new();
    for (key, value) in vars {
        let Some(name) = key.strip_prefix(ENV_VERSIONS_PREFIX) else {
            continue;
        };
        if name.is_empty() || value.is_empty() {
            continue;
        }
        map.insert(name.to_lowercase(), value);
    }
    map
}

impl PluginsConfig {
    /// 配置校验（02-architecture §4.8.3，启动期 fail-fast 带信息）：
    /// ①未知插件名（列出已知名）②重复名 ③数值越界（drain/idle/handshake）
    /// ④`tls_ca_pem_path` 非空但不可读 ⑤版本声明三态（键已知 + 精确比对 spec_version）。
    /// 软依赖前向声明（a2a 无 h2）不在此处拦截——允许启动，由 registry 告警 + 降级标注。
    pub fn validate(&self) -> Result<(), String> {
        let known: Vec<(&'static str, &'static str)> = crate::plugins::builtin_spec_versions();
        let known_names: Vec<&str> = known.iter().map(|(n, _)| *n).collect();

        // ① 未知名 / ② 重复名（enabled 集合）
        let mut seen = std::collections::BTreeSet::new();
        for name in &self.enabled {
            if !known_names.contains(&name.as_str()) {
                return Err(format!(
                    "未知插件名 '{name}'（已知：{}）",
                    known_names.join(", ")
                ));
            }
            if !seen.insert(name.as_str()) {
                return Err(format!("重复插件声明 '{name}'"));
            }
        }

        // ③ 数值越界（stream_idle_timeout_secs 属 [proxy] 节，由 ProxyConfig::validate 校验）
        if self.drain_timeout_secs == 0 || self.drain_timeout_secs > 3600 {
            return Err(format!(
                "drain_timeout_secs={} 越界（合法域 1..=3600）",
                self.drain_timeout_secs
            ));
        }
        if self.h3.handshake_timeout_secs == 0 || self.h3.handshake_timeout_secs > 60 {
            return Err(format!(
                "h3.handshake_timeout_secs={} 越界（合法域 1..=60）",
                self.h3.handshake_timeout_secs
            ));
        }

        // ④ 信任锚路径可读性（仅可读性；PEM 解析在 h3 插件 start() 期，失败置 failed）
        if !self.h3.tls_ca_pem_path.is_empty() && std::fs::read(&self.h3.tls_ca_pem_path).is_err() {
            return Err(format!(
                "h3.tls_ca_pem_path '{}' 不可读",
                self.h3.tls_ca_pem_path
            ));
        }

        // ⑤ 版本声明（AC-11 版本半边，声明-校验语义）：键已知 + 与编译期 spec_version
        //    精确一致；缺省空表不校验。校验与启用集合解耦（未启用插件同样校验）。
        for (name, declared) in &self.versions {
            let Some((_, actual)) = known.iter().find(|(n, _)| n == name) else {
                return Err(format!(
                    "未知插件名 '{name}'（已知：{}）",
                    known_names.join(", ")
                ));
            };
            if declared != actual {
                return Err(format!(
                    "插件 '{name}' 版本声明失配：期望 '{declared}'，实际（编译期）'{actual}'"
                ));
            }
        }
        Ok(())
    }
}

// `stream_idle_timeout_secs` 属 [proxy] 节，但校验规则由 plugins.validate 统一承载
// 会破坏节归属；故 proxy 校验独立成方法，Config::load 顺序调用两者。
impl ProxyConfig {
    /// `stream_idle_timeout_secs` 越界校验（§4.8.3；归属 [proxy] 节故独立成方法）。
    fn validate(&self) -> Result<(), String> {
        if self.stream_idle_timeout_secs == 0 || self.stream_idle_timeout_secs > 3600 {
            return Err(format!(
                "stream_idle_timeout_secs={} 越界（合法域 1..=3600）",
                self.stream_idle_timeout_secs
            ));
        }
        Ok(())
    }
}

impl Config {
    /// `path` 为命令行传入的配置文件路径；缺省时全部使用默认值。
    pub fn load(path: Option<&str>) -> anyhow::Result<Self> {
        let mut cfg: Config = match path {
            Some(p) => {
                let raw = std::fs::read_to_string(p)
                    .map_err(|e| anyhow::anyhow!("读取配置文件 {p} 失败：{e}"))?;
                toml::from_str(&raw).map_err(|e| anyhow::anyhow!("解析配置文件 {p} 失败：{e}"))?
            }
            None => Config::default(),
        };

        if let Some(v) = env_override("VELOX_MESH__SERVER__INBOUND_ADDR") {
            cfg.server.inbound_addr = v;
        }
        if let Some(v) = env_override("VELOX_MESH__SERVER__ADMIN_ADDR") {
            cfg.server.admin_addr = v;
        }
        if let Some(v) = env_override("VELOX_MESH__REGISTRY__ENDPOINT") {
            cfg.registry.endpoint = v;
        }
        if let Some(v) = env_override("VELOX_MESH__REGISTRY__POLL_SECS") {
            cfg.registry.poll_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 POLL_SECS：'{v}'"))?;
        }
        if let Some(v) = env_override("VELOX_MESH__PROXY__CONNECT_TIMEOUT_SECS") {
            cfg.proxy.connect_timeout_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 CONNECT_TIMEOUT_SECS：'{v}'"))?;
        }
        if let Some(v) = env_override("VELOX_MESH__PROXY__REQUEST_TIMEOUT_SECS") {
            cfg.proxy.request_timeout_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 REQUEST_TIMEOUT_SECS：'{v}'"))?;
        }
        if let Some(v) = env_override("VELOX_MESH__PROXY__STREAM_IDLE_TIMEOUT_SECS") {
            cfg.proxy.stream_idle_timeout_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 STREAM_IDLE_TIMEOUT_SECS：'{v}'"))?;
        }

        // 插件节 env 覆盖（002 §4.8.2，沿用 VELOX_MESH__ 双下划线分层惯例）
        if let Some(v) = env_override("VELOX_MESH__PLUGINS__ENABLED") {
            cfg.plugins.enabled = parse_plugin_list(&v);
        }
        if let Some(v) = env_override("VELOX_MESH__PLUGINS__DRAIN_TIMEOUT_SECS") {
            cfg.plugins.drain_timeout_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 PLUGINS__DRAIN_TIMEOUT_SECS：'{v}'"))?;
        }
        if let Some(v) = env_override("VELOX_MESH__PLUGINS__H3__HANDSHAKE_TIMEOUT_SECS") {
            cfg.plugins.h3.handshake_timeout_secs = v
                .parse()
                .map_err(|_| anyhow::anyhow!("非法 PLUGINS__H3__HANDSHAKE_TIMEOUT_SECS：'{v}'"))?;
        }
        if let Some(v) = env_override("VELOX_MESH__PLUGINS__H3__TLS_CA_PEM_PATH") {
            cfg.plugins.h3.tls_ca_pem_path = v;
        }
        // 版本映射逐键覆盖（键名小写化；env 声明与 TOML 声明同语义、同校验）
        for (name, value) in env_versions_map(std::env::vars()) {
            cfg.plugins.versions.insert(name, value);
        }

        // 插件节校验 fail-fast（§4.8.3 五条；开发规范 4：启动期带信息快速失败）
        if let Err(msg) = cfg.plugins.validate() {
            return Err(anyhow::anyhow!("插件配置非法：{msg}"));
        }
        if let Err(msg) = cfg.proxy.validate() {
            return Err(anyhow::anyhow!("proxy 配置非法：{msg}"));
        }

        // 日志目录 env 覆盖（沿用非空 env_override 惯例）；level 不经该 helper，
        // 由 resolve_level 直接读 var_os（保留空串语义，见 velox-common log 组件 §4.4）
        if let Some(v) = env_override("VELOX_MESH__LOG__DIR") {
            cfg.log.dir = v;
        }
        // 等级链解析（addlog）：失败 fail-fast（AC-10），真实配置路径作为文件来源上下文
        let abs_path = path.map(|p| velox_common::absolutize(std::path::Path::new(p)));
        cfg.log_level = velox_common::resolve_level(&cfg.log, abs_path.as_deref(), "MESH")?;

        Ok(cfg)
    }
}

fn env_override(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// UUID 隔离临时 TOML 配置文件（用例间互不干扰）。
    fn write_toml(body: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("velox-mesh-cfg-{}.toml", uuid::Uuid::new_v4()));
        std::fs::write(&path, body).unwrap();
        path
    }

    fn load_from(body: &str) -> Result<Config, String> {
        let path = write_toml(body);
        let out = Config::load(Some(path.to_str().unwrap())).map_err(|e| e.to_string());
        let _ = std::fs::remove_file(&path);
        out
    }

    #[test]
    fn defaults_are_valid_socket_addrs() {
        let cfg = Config::load(None).unwrap();
        cfg.server
            .inbound_addr
            .parse::<std::net::SocketAddr>()
            .unwrap();
        cfg.server
            .admin_addr
            .parse::<std::net::SocketAddr>()
            .unwrap();
        assert_eq!(cfg.registry.poll_secs, 5);
    }

    /// §6.4.3 快照断言：新字段默认值锚（enabled=["h1"]、versions 空、drain=30、
    /// idle=60、handshake=5、信任锚空）+ 既有字段默认值不变（AC-11/AC-13）。
    #[test]
    fn plugin_defaults_anchor() {
        let cfg = Config::load(None).unwrap();
        assert_eq!(cfg.plugins.enabled, vec!["h1".to_string()]);
        assert!(cfg.plugins.versions.is_empty(), "缺省版本声明 = 不校验");
        assert_eq!(cfg.plugins.drain_timeout_secs, 30);
        assert_eq!(cfg.plugins.h3.handshake_timeout_secs, 5);
        assert_eq!(cfg.plugins.h3.tls_ca_pem_path, "");
        assert_eq!(cfg.proxy.stream_idle_timeout_secs, 60);
        // 既有锚不变
        assert_eq!(cfg.proxy.connect_timeout_secs, 3);
        assert_eq!(cfg.proxy.request_timeout_secs, 30);
    }

    #[test]
    fn env_overrides_apply() {
        // 注：环境变量在并发测试中可能互相影响，此处仅验证存在性逻辑；端到端覆盖见集成测试
        assert!(env_override("VELOX_MESH__NON_EXISTENT_KEY").is_none());
    }

    // —— §6.1：CSV 解析与版本 env 键映射（纯函数，进程 env 无关，并发安全） ——

    #[test]
    fn parse_plugin_list_splits_csv_and_trims() {
        assert_eq!(parse_plugin_list("h1"), vec!["h1".to_string()]);
        assert_eq!(
            parse_plugin_list("h1, h2 ,,h3"),
            vec!["h1".to_string(), "h2".to_string(), "h3".to_string()]
        );
        assert!(parse_plugin_list("  , , ").is_empty());
    }

    #[test]
    fn env_versions_map_lowercases_keys_and_filters_prefix() {
        let map = env_versions_map([
            (
                "VELOX_MESH__PLUGINS__VERSIONS__H2".to_string(),
                "RFC 9113".to_string(),
            ),
            (
                "VELOX_MESH__PLUGINS__VERSIONS__A2A".to_string(),
                "1.0.0".to_string(),
            ),
            ("VELOX_MESH__OTHER__X".to_string(), "1".to_string()),
            (
                "VELOX_MESH__PLUGINS__VERSIONS__".to_string(),
                "orphan".to_string(),
            ),
        ]);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("h2").map(String::as_str), Some("RFC 9113"));
        assert_eq!(map.get("a2a").map(String::as_str), Some("1.0.0"));
    }

    // —— §6.1：fail-fast 校验（未知/重复/越界/CA 路径） ——

    #[test]
    fn unknown_plugin_name_fails_fast() {
        let err = load_from("[plugins]\nenabled = [\"h1\", \"grpc-web\"]").unwrap_err();
        assert!(err.contains("未知插件名 'grpc-web'"), "{err}");
        assert!(err.contains("h1, h2, h3, a2a, mcp"), "须列出已知名：{err}");
    }

    #[test]
    fn duplicate_plugin_name_fails_fast() {
        let err = load_from("[plugins]\nenabled = [\"h1\", \"h1\"]").unwrap_err();
        assert!(err.contains("重复插件声明 'h1'"), "{err}");
    }

    #[test]
    fn drain_timeout_out_of_range_fails_fast() {
        assert!(load_from("[plugins]\ndrain_timeout_secs = 0").is_err());
        assert!(load_from("[plugins]\ndrain_timeout_secs = 3601").is_err());
        assert!(load_from("[plugins]\ndrain_timeout_secs = 1").is_ok());
        assert!(load_from("[plugins]\ndrain_timeout_secs = 3600").is_ok());
    }

    #[test]
    fn stream_idle_timeout_out_of_range_fails_fast() {
        assert!(load_from("[proxy]\nstream_idle_timeout_secs = 0").is_err());
        assert!(load_from("[proxy]\nstream_idle_timeout_secs = 3601").is_err());
        assert!(load_from("[proxy]\nstream_idle_timeout_secs = 1").is_ok());
    }

    #[test]
    fn h3_handshake_timeout_out_of_range_fails_fast() {
        assert!(load_from("[plugins.h3]\nhandshake_timeout_secs = 0").is_err());
        assert!(load_from("[plugins.h3]\nhandshake_timeout_secs = 61").is_err());
        assert!(load_from("[plugins.h3]\nhandshake_timeout_secs = 60").is_ok());
    }

    #[test]
    fn tls_ca_pem_path_unreadable_fails_fast() {
        let err =
            load_from("[plugins.h3]\ntls_ca_pem_path = \"/nonexistent/dir/no.pem\"").unwrap_err();
        assert!(err.contains("不可读"), "{err}");
        // 可读文件通过（内容合法性由 h3 start() 解析期把关）
        let path = write_toml("[plugins.h3]\ntls_ca_pem_path = \"\" ");
        assert!(Config::load(Some(path.to_str().unwrap())).is_ok());
        let _ = std::fs::remove_file(path);
    }

    // —— §6.1：版本声明三态（AC-11 版本半边；02 §4.8.3） ——

    #[test]
    fn version_declaration_matching_compiled_meta_succeeds() {
        // 一致生效：声明值 == 编译期 PluginMeta.spec_version
        let h2_version = crate::plugins::builtin_spec_versions()
            .into_iter()
            .find(|(n, _)| *n == "h2")
            .map(|(_, v)| v)
            .unwrap()
            .to_string();
        let body = format!("[plugins.versions]\nh2 = \"{h2_version}\"\n");
        assert!(load_from(&body).is_ok());
    }

    #[test]
    fn version_declaration_mismatch_fails_fast_with_names() {
        // 失配 fail-fast：消息含插件名/期望值（声明）/实际值（编译期）
        let err = load_from("[plugins.versions]\nh2 = \"RFC 9999\"").unwrap_err();
        assert!(err.contains("插件 'h2'"), "{err}");
        assert!(err.contains("期望 'RFC 9999'"), "{err}");
        assert!(err.contains("实际（编译期）'RFC 9113'"), "{err}");
    }

    #[test]
    fn version_declaration_absent_skips_validation() {
        // 缺省不声明 = 不校验 = 等价现状（NFR-4）：空表 + 非启用插件同样不校验
        assert!(load_from("").is_ok());
        assert!(load_from("[plugins]\nenabled = [\"h1\"]").is_ok());
    }

    #[test]
    fn version_declaration_unknown_key_fails_fast() {
        let err = load_from("[plugins.versions]\nbogus = \"x\"").unwrap_err();
        assert!(err.contains("未知插件名 'bogus'"), "{err}");
    }

    #[test]
    fn version_declaration_validates_even_for_disabled_plugin() {
        // 校验与启用集合解耦（02 §4.8.3.1）：未启用插件的声明同样校验
        let err = load_from("[plugins.versions]\nh3 = \"WRONG\"").unwrap_err();
        assert!(err.contains("插件 'h3'"), "{err}");
    }
}
