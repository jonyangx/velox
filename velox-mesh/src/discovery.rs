//! 服务发现：从 velox-registry 经 Watch 长轮询或周期拉取维护健康实例快照，供代理转发使用。
//!
//! 降级语义：registry 不可达时沿用最后一次成功快照（只读），热路径不依赖中心组件。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use futures::stream::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use uuid::Uuid;

use crate::config::{DiscoveryMode, LoadBalancerStrategy};
use crate::stream::{InflightCell, InflightGuard};

fn default_healthy_true() -> bool {
    true
}

/// registry 返回的实例视图（仅 mesh 感兴趣的字段，与 registry 的 InstanceView 对齐）。
#[derive(Debug, Deserialize)]
struct RegistryInstance {
    id: Uuid,
    address: String,
    port: u16,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
    #[serde(default = "default_healthy_true")]
    healthy: bool,
}

/// registry `/api/v1/registry/watch` 响应体（与 velox-registry / MockRegistryServer 契约对齐）。
#[derive(Debug, Deserialize)]
struct RegistryWatchResponse {
    index: u64,
    services: BTreeMap<String, Vec<RegistryInstance>>,
}

/// 解析实例权重：`metadata["weight"]` 仅 `1..=100` 合法，其余（缺失/0/负数/非数字/>100）回退 `1`。
fn parse_weight(metadata: &BTreeMap<String, String>) -> u32 {
    metadata
        .get("weight")
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&w| (1..=100).contains(&w))
        .unwrap_or(1)
}

/// 服务发现连接状态（管理面 `/api/v1/mesh/status` 观测用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchState {
    Connected,
    Degraded,
    Polling,
}

impl WatchState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Degraded => "degraded",
            Self::Polling => "polling",
        }
    }
}

/// 服务发现运行态视图。
#[derive(Debug, Clone)]
pub struct WatchStatus {
    pub discovery_mode: &'static str,
    pub state: WatchState,
    pub index: Option<u64>,
    pub last_contact_at: Option<Instant>,
}

/// Watch 长轮询与退避重连参数。
#[derive(Debug, Clone, Copy)]
pub struct WatchOptions {
    pub timeout: Duration,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
}

pub type SnapshotHook = Arc<dyn Fn(&HashMap<String, HashSet<Uuid>>) + Send + Sync>;

/// 可转发的一个上游端点。
#[derive(Debug, Clone, Serialize)]
pub struct Endpoint {
    pub instance_id: Uuid,
    pub address: String,
    pub port: u16,
}

impl Endpoint {
    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.address, self.port)
    }
}

/// 一次成功拉取的全量快照（只含健康实例）。
#[derive(Debug, Default)]
pub struct Snapshot {
    /// BTreeMap 保证输出顺序稳定，便于调试对比
    pub services: BTreeMap<String, Vec<Endpoint>>,
    pub fetched_at: Option<Instant>,
}

impl Snapshot {
    pub fn service_count(&self) -> usize {
        self.services.len()
    }

    pub fn instance_count(&self) -> usize {
        self.services.values().map(|v| v.len()).sum()
    }

    pub fn age_secs(&self) -> Option<u64> {
        self.fetched_at.map(|t| t.elapsed().as_secs())
    }
}

/// 只读探测结果：区分「服务不存在」与「存在但无健康实例」（GATE1 观察项 N-2）。
pub struct PeekOutcome {
    /// 探测时刻快照的原子视图（E-9：后续步骤全部使用该份 Arc，不受并发刷新影响）
    pub snapshot: Arc<Snapshot>,
    /// 快照中是否存在该服务名
    pub found: bool,
    /// 该服务的健康实例数
    pub healthy_instances: usize,
    /// 预览选中实例；Some 当且仅当 healthy_instances > 0
    pub selected: Option<Endpoint>,
}

/// 单服务实例拉取的并发上限。
///
/// 取舍：registry 是单一中心组件，无上限并发会对它造成瞬时连接风暴
/// （fd 与内存压力）；而服务数通常在几十量级，16 路并发已能把
/// 「1 + N」次串行往返压缩到约 N/16 批，刷新延迟不再随服务数线性增长。
/// 同时 reqwest 客户端按目标地址复用连接池，16 也在单主机连接数的合理区间内。
const INSTANCE_FETCH_CONCURRENCY: usize = 16;

pub struct Discovery {
    endpoint: String,
    http: reqwest::Client,
    /// 仅短暂替换 `Arc<Snapshot>`，不跨 `.await`，故用 std 锁
    snapshot: RwLock<Arc<Snapshot>>,
    /// 轮询负载均衡游标
    next: AtomicUsize,
    /// 实例权重表（`metadata["weight"]` 1..=100，缺省/非法记 1；保持 `Endpoint` 零字段变更）
    weights: RwLock<HashMap<Uuid, u32>>,
    /// 实例元数据缓存（供同区优先与灰度路由筛选；保持 `Endpoint`/`Snapshot` 零字段变更，010）
    metadata: RwLock<HashMap<Uuid, BTreeMap<String, String>>>,
    /// 实例在途计数 cell 映射（供 `least_connections` 读数与 `InflightGuard` 签发）
    inflight: RwLock<HashMap<Uuid, Arc<InflightCell>>>,
    /// Nginx Smooth WRR 每服务当前权重表
    wrr_states: Mutex<HashMap<String, HashMap<Uuid, i64>>>,
    /// 发现模式与连接状态（管理面 `/api/v1/mesh/status` 观测用）
    watch_status: RwLock<WatchStatus>,
    /// 快照更新联动钩子（供 `ProtectionManager::on_snapshot_updated` 清理离线实例状态）
    snapshot_hook: RwLock<Option<SnapshotHook>>,
}

impl Discovery {
    pub fn new(endpoint: String, http: reqwest::Client) -> Self {
        Self {
            endpoint,
            http,
            snapshot: RwLock::new(Arc::new(Snapshot::default())),
            next: AtomicUsize::new(0),
            weights: RwLock::new(HashMap::new()),
            metadata: RwLock::new(HashMap::new()),
            inflight: RwLock::new(HashMap::new()),
            wrr_states: Mutex::new(HashMap::new()),
            watch_status: RwLock::new(WatchStatus {
                discovery_mode: "poll",
                state: WatchState::Polling,
                index: None,
                last_contact_at: None,
            }),
            snapshot_hook: RwLock::new(None),
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// 设置服务发现模式：`Watch` 初始置 `Degraded` 待首拉成功转 `Connected`，`Poll` 置 `Polling`。
    pub fn set_discovery_mode(&self, mode: DiscoveryMode) {
        let mut status = self.watch_status.write().unwrap_or_else(|e| e.into_inner());
        match mode {
            DiscoveryMode::Watch => {
                status.discovery_mode = "watch";
                status.state = WatchState::Degraded;
            }
            DiscoveryMode::Poll => {
                status.discovery_mode = "poll";
                status.state = WatchState::Polling;
            }
        }
    }

    /// 获取当前服务发现状态快照。
    pub fn watch_status(&self) -> WatchStatus {
        self.watch_status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 注册快照更新回调（快照替换后触发，用于清理离线实例的保护状态）。
    pub fn set_snapshot_hook(&self, hook: SnapshotHook) {
        *self
            .snapshot_hook
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// 仅测试缝：直接注入实例权重表（避免改动 `Endpoint` 公开字段）。
    #[doc(hidden)]
    pub fn set_instance_weights(&self, weights: HashMap<Uuid, u32>) {
        *self.weights.write().unwrap_or_else(|e| e.into_inner()) = weights;
    }

    /// 仅测试缝：直接注入实例元数据表（避免改动 `Endpoint` / `Snapshot` 公开字段，010）。
    #[doc(hidden)]
    pub fn set_instance_metadata(&self, metadata: HashMap<Uuid, BTreeMap<String, String>>) {
        *self.metadata.write().unwrap_or_else(|e| e.into_inner()) = metadata;
    }

    /// 读取单个实例的元数据快照副本（010）。
    pub fn instance_metadata(&self, instance_id: Uuid) -> Option<BTreeMap<String, String>> {
        self.metadata
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&instance_id)
            .cloned()
    }

    /// 读取全部活跃实例的元数据表副本（010）。
    pub fn all_metadata(&self) -> HashMap<Uuid, BTreeMap<String, String>> {
        self.metadata
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 在单次短读锁内访问实例元数据表，避免热路径逐实例加锁或整表克隆（010）。
    pub fn with_metadata<R, F>(&self, f: F) -> R
    where
        F: FnOnce(&HashMap<Uuid, BTreeMap<String, String>>) -> R,
    {
        let guard = self.metadata.read().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    /// 全量刷新快照；成功返回健康实例总数。
    ///
    /// 失败语义分两级：
    /// - 服务列表拉取失败：整体失败（沿用最后一次成功快照的降级语义，由调用方告警）；
    /// - 单个服务的实例拉取失败：仅该服务降级为空列表并告警，其余服务正常入库。
    ///   取舍：mesh 的职责是尽力转发，个别服务的实例数据缺失只影响该服务本身，
    ///   不应让整次刷新失败、把所有服务都打回旧快照。
    pub async fn refresh(&self) -> anyhow::Result<usize> {
        let services: Vec<String> = self
            .http
            .get(format!("{}/api/v1/registry/services", self.endpoint))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        // 所有服务的实例拉取并发进行，用 buffer_unordered 限流（并发上限见常量注释）
        let fetches = services.into_iter().map(|service| {
            let http = self.http.clone();
            let url = format!(
                "{}/api/v1/registry/services/{service}/instances?healthy=true",
                self.endpoint
            );
            async move {
                let instances = fetch_instances(http, url).await;
                (service, instances)
            }
        });
        let mut results =
            futures::stream::iter(fetches).buffer_unordered(INSTANCE_FETCH_CONCURRENCY);

        let mut map = BTreeMap::new();
        let mut weights = HashMap::new();
        let mut metadata = HashMap::new();
        let mut total = 0usize;
        while let Some((service, instances)) = results.next().await {
            match instances {
                Ok(list) => {
                    let endpoints: Vec<Endpoint> = list
                        .into_iter()
                        .filter(|i| i.healthy)
                        .map(|i| {
                            weights.insert(i.id, parse_weight(&i.metadata));
                            metadata.insert(i.id, i.metadata);
                            Endpoint {
                                instance_id: i.id,
                                address: i.address,
                                port: i.port,
                            }
                        })
                        .collect();
                    total += endpoints.len();
                    map.insert(service, endpoints);
                }
                Err(e) => {
                    // 单服务失败降级为空列表，不拖垮整次刷新（取舍见方法注释）
                    tracing::warn!(
                        service = %service,
                        error = %e,
                        "拉取服务实例失败，该服务降级为空列表"
                    );
                    map.insert(service, Vec::new());
                }
            }
        }

        self.apply_snapshot(map, weights, metadata);
        {
            let mut st = self.watch_status.write().unwrap_or_else(|e| e.into_inner());
            st.last_contact_at = Some(Instant::now());
        }
        Ok(total)
    }

    /// 统一快照安装入口：替换 `snapshot`、`weights` 与 `metadata`、清理离线状态、触发 `snapshot_hook`。
    fn apply_snapshot(
        &self,
        map: BTreeMap<String, Vec<Endpoint>>,
        weights: HashMap<Uuid, u32>,
        metadata: HashMap<Uuid, BTreeMap<String, String>>,
    ) {
        let snapshot = Arc::new(Snapshot {
            services: map,
            fetched_at: Some(Instant::now()),
        });
        *self.weights.write().unwrap_or_else(|e| e.into_inner()) = weights;
        *self.metadata.write().unwrap_or_else(|e| e.into_inner()) = metadata;
        *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&snapshot);
        self.on_snapshot_installed(&snapshot);
    }

    /// 快照替换后的收尾：清理离线实例的 `metadata`、`inflight` cell 与下线服务 WRR 状态，并触发外部钩子。
    fn on_snapshot_installed(&self, snapshot: &Snapshot) {
        let mut active_by_service: HashMap<String, HashSet<Uuid>> =
            HashMap::with_capacity(snapshot.services.len());
        let mut all_active: HashSet<Uuid> = HashSet::new();
        for (service, endpoints) in &snapshot.services {
            let mut ids = HashSet::with_capacity(endpoints.len());
            for ep in endpoints {
                ids.insert(ep.instance_id);
                all_active.insert(ep.instance_id);
            }
            active_by_service.insert(service.clone(), ids);
        }

        self.metadata
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id, _| all_active.contains(id));

        self.inflight
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id, _| all_active.contains(id));

        self.wrr_states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|svc, _| active_by_service.contains_key(svc));

        let hook = self
            .snapshot_hook
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(&active_by_service);
        }
    }

    /// 当前快照（`Arc` 克隆，热路径读取几乎无锁开销）。
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 轮询选取目标服务的一个健康实例。
    pub fn pick(&self, service: &str) -> Option<Endpoint> {
        let snapshot = self.snapshot();
        let endpoints = snapshot.services.get(service)?;
        if endpoints.is_empty() {
            return None;
        }
        let idx = self.next.fetch_add(1, Ordering::Relaxed) % endpoints.len();
        Some(endpoints[idx].clone())
    }

    /// 按指定负载均衡策略选取健康实例，支持排除列表（重试避开已失败实例）与候选过滤（Outlier + Panic 兜底）。
    ///
    /// 返回选中端点及该实例的 RAII [`InflightGuard`]（供 `least_connections` 实时统计在途数）。
    pub fn pick_with_policy<F>(
        &self,
        service: &str,
        strategy: LoadBalancerStrategy,
        excluded: &HashSet<Uuid>,
        filter_fn: F,
    ) -> Option<(Endpoint, InflightGuard)>
    where
        F: FnOnce(&[Endpoint]) -> Vec<Endpoint>,
    {
        let snapshot = self.snapshot();
        let endpoints = snapshot.services.get(service)?;
        let remaining: Vec<Endpoint> = endpoints
            .iter()
            .filter(|ep| !excluded.contains(&ep.instance_id))
            .cloned()
            .collect();
        if remaining.is_empty() {
            return None;
        }
        let candidates = filter_fn(&remaining);
        if candidates.is_empty() {
            return None;
        }

        let selected = match strategy {
            LoadBalancerStrategy::RoundRobin => {
                let idx = self.next.fetch_add(1, Ordering::Relaxed) % candidates.len();
                candidates[idx].clone()
            }
            LoadBalancerStrategy::LeastConnections => self.select_least_connections(&candidates),
            LoadBalancerStrategy::WeightedRoundRobin => {
                self.select_smooth_wrr(service, &candidates)
            }
        };

        let cell = self.get_or_create_inflight_cell(selected.instance_id);
        Some((selected, InflightGuard::acquire(&cell)))
    }

    fn select_least_connections(&self, candidates: &[Endpoint]) -> Endpoint {
        let len = candidates.len();
        let inflight_map = self.inflight.read().unwrap_or_else(|e| e.into_inner());
        let inflight_of =
            |id: &Uuid| -> usize { inflight_map.get(id).map_or(0, |cell| cell.count()) };

        if len <= 16 {
            let start = self.next.fetch_add(1, Ordering::Relaxed) % len;
            let mut best_idx = start;
            let mut best_count = inflight_of(&candidates[start].instance_id);
            for offset in 1..len {
                let idx = (start + offset) % len;
                let count = inflight_of(&candidates[idx].instance_id);
                if count < best_count {
                    best_count = count;
                    best_idx = idx;
                }
            }
            candidates[best_idx].clone()
        } else {
            // Power-of-Two-Choices：轮转步进抽 2 个不同候选比较在途数
            let tick = self.next.fetch_add(1, Ordering::Relaxed);
            let idx_a = tick % len;
            let step = (tick / len) % (len - 1) + 1;
            let idx_b = (idx_a + step) % len;
            let chosen = if inflight_of(&candidates[idx_a].instance_id)
                <= inflight_of(&candidates[idx_b].instance_id)
            {
                idx_a
            } else {
                idx_b
            };
            candidates[chosen].clone()
        }
    }

    fn select_smooth_wrr(&self, service: &str, candidates: &[Endpoint]) -> Endpoint {
        let eff_weights: Vec<i64> = {
            let weights_map = self.weights.read().unwrap_or_else(|e| e.into_inner());
            candidates
                .iter()
                .map(|ep| {
                    weights_map
                        .get(&ep.instance_id)
                        .copied()
                        .filter(|&w| (1..=100).contains(&w))
                        .unwrap_or(1) as i64
                })
                .collect()
        };
        let total_weight: i64 = eff_weights.iter().sum();

        let candidate_ids: HashSet<Uuid> = candidates.iter().map(|ep| ep.instance_id).collect();
        let mut states = self.wrr_states.lock().unwrap_or_else(|e| e.into_inner());
        let svc_state = states.entry(service.to_string()).or_default();
        // 惰性清理不在本轮候选中的旧 key
        svc_state.retain(|id, _| candidate_ids.contains(id));

        let mut best_idx = 0usize;
        let mut best_current = i64::MIN;
        for (idx, (ep, &eff_w)) in candidates.iter().zip(eff_weights.iter()).enumerate() {
            let current = svc_state.entry(ep.instance_id).or_insert(0);
            *current += eff_w;
            if *current > best_current {
                best_current = *current;
                best_idx = idx;
            }
        }
        let chosen_id = candidates[best_idx].instance_id;
        if let Some(chosen_current) = svc_state.get_mut(&chosen_id) {
            *chosen_current -= total_weight;
        }
        candidates[best_idx].clone()
    }

    fn get_or_create_inflight_cell(&self, instance_id: Uuid) -> Arc<InflightCell> {
        {
            let r = self.inflight.read().unwrap_or_else(|e| e.into_inner());
            if let Some(cell) = r.get(&instance_id) {
                return Arc::clone(cell);
            }
        }
        let mut w = self.inflight.write().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            w.entry(instance_id)
                .or_insert_with(|| Arc::new(InflightCell::new())),
        )
    }

    /// 只读预览（链路探测用）：不推进轮询游标（FR-6/Q5/AC-5）。
    ///
    /// 实现仅用 `snapshot()`（Arc 克隆）与 `next.load()`，不写任何状态、不触碰锁写
    /// 路径；idx 公式与 `pick()` 一致（load 替代 fetch_add）。
    /// 并发语义（诚实声明，02-architecture §4.5）：并发真实流量会在探测间隙推进游标，
    /// 因此预览结果是「探测时刻将选中者」的 advisory 快照（报告以 `preview: true`
    /// 显性化）；单探测内部快照 + 游标读取自洽，满足 E-9 原子视图要求。
    pub fn peek(&self, service: &str) -> PeekOutcome {
        let snapshot = self.snapshot();
        let Some(endpoints) = snapshot.services.get(service) else {
            return PeekOutcome {
                snapshot,
                found: false,
                healthy_instances: 0,
                selected: None,
            };
        };
        let healthy_instances = endpoints.len();
        let selected = if healthy_instances > 0 {
            let idx = self.next.load(Ordering::Relaxed) % healthy_instances;
            Some(endpoints[idx].clone())
        } else {
            None
        };
        PeekOutcome {
            snapshot,
            found: true,
            healthy_instances,
            selected,
        }
    }

    /// 仅测试缝（02-architecture §6.2/A-8）：直接注入快照，集成测试无需起真实
    /// registry。`#[doc(hidden)]` + 命名约定控制生产误用风险，不进入任何生产请求路径。
    #[doc(hidden)]
    pub fn install_snapshot(&self, snapshot: Arc<Snapshot>) {
        *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&snapshot);
        self.on_snapshot_installed(&snapshot);
    }
}

/// 拉取单个服务的健康实例列表。
async fn fetch_instances(
    http: reqwest::Client,
    url: String,
) -> anyhow::Result<Vec<RegistryInstance>> {
    Ok(http
        .get(&url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

/// 发起一次 `/api/v1/registry/watch` 长轮询请求并解析 JSON 响应（非 200 视为失败）。
async fn fetch_watch(http: &reqwest::Client, url: &str) -> anyhow::Result<RegistryWatchResponse> {
    let resp = http.get(url).send().await?;
    let status = resp.status();
    if status != reqwest::StatusCode::OK {
        anyhow::bail!("registry watch returned non-200 status: {status}");
    }
    let body = resp.json::<RegistryWatchResponse>().await?;
    Ok(body)
}

/// 指数退避 + `[delay/2, delay]` 抖动计算（利用 `Uuid::new_v4` 随机字节，零新增依赖）。
fn compute_watch_backoff(opts: WatchOptions, attempt: u32) -> Duration {
    let base_ms = u64::try_from(opts.backoff_base.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let max_ms = u64::try_from(opts.backoff_max.as_millis())
        .unwrap_or(u64::MAX)
        .max(base_ms);
    let factor = 1u64 << attempt.min(16);
    let delay_ms = base_ms.saturating_mul(factor).min(max_ms);
    let half_ms = delay_ms / 2;
    let span_ms = delay_ms.saturating_sub(half_ms);
    if span_ms == 0 {
        return Duration::from_millis(delay_ms);
    }
    let bytes = *Uuid::new_v4().as_bytes();
    let rand_u64 = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let jitter_ms = half_ms + (rand_u64 % span_ms.saturating_add(1));
    Duration::from_millis(jitter_ms)
}

/// 后台 Watch 长轮询循环（FR-6）：
/// - 首轮无 `index` 拉全量快照，之后带 `index` 挂起长轮询；
/// - 过滤 `healthy == true`，保留服务键以维持 `peek()` 两态区分；
/// - `index` 不变（超时空转 200）不覆盖快照，仅刷新 `last_contact_at` 与 `Connected`；
/// - 网络错/非 200/JSON 错转 `Degraded`，保留旧快照只读降级，指数退避 + 抖动重连；
/// - 全程响应 `shutdown` 通道优雅退出。
pub async fn run_watcher(
    discovery: Arc<Discovery>,
    watch_http: reqwest::Client,
    opts: WatchOptions,
    mut shutdown: watch::Receiver<bool>,
) {
    if *shutdown.borrow() {
        return;
    }

    {
        let mut st = discovery
            .watch_status
            .write()
            .unwrap_or_else(|e| e.into_inner());
        st.discovery_mode = "watch";
        if st.state == WatchState::Polling {
            st.state = WatchState::Degraded;
        }
    }

    let timeout_secs = opts.timeout.as_secs().clamp(1, 300);
    let base = discovery.endpoint().trim_end_matches('/').to_string();
    let mut last_index: Option<u64> = None;
    let mut attempt: u32 = 0;

    loop {
        let url = match last_index {
            None => format!("{base}/api/v1/registry/watch?timeout_secs={timeout_secs}"),
            Some(idx) => {
                format!("{base}/api/v1/registry/watch?index={idx}&timeout_secs={timeout_secs}")
            }
        };

        let result = tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow_and_update() {
                    tracing::info!("registry watch 任务收到关停信号，退出");
                    return;
                }
                continue;
            }
            res = fetch_watch(&watch_http, &url) => res,
        };

        match result {
            Ok(watch_resp) => {
                attempt = 0;
                if last_index != Some(watch_resp.index) {
                    let mut map = BTreeMap::new();
                    let mut weights = HashMap::new();
                    let mut metadata = HashMap::new();
                    for (service, instances) in watch_resp.services {
                        let endpoints: Vec<Endpoint> = instances
                            .into_iter()
                            .filter(|i| i.healthy)
                            .map(|i| {
                                weights.insert(i.id, parse_weight(&i.metadata));
                                metadata.insert(i.id, i.metadata);
                                Endpoint {
                                    instance_id: i.id,
                                    address: i.address,
                                    port: i.port,
                                }
                            })
                            .collect();
                        map.insert(service, endpoints);
                    }
                    discovery.apply_snapshot(map, weights, metadata);
                    last_index = Some(watch_resp.index);
                    let mut st = discovery
                        .watch_status
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    st.discovery_mode = "watch";
                    st.state = WatchState::Connected;
                    st.index = Some(watch_resp.index);
                    st.last_contact_at = Some(Instant::now());
                    tracing::debug!(index = watch_resp.index, "registry watch snapshot applied");
                } else {
                    // 超时空转 200：不覆盖快照，仅刷新联系时间与连接态
                    let mut st = discovery
                        .watch_status
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    st.discovery_mode = "watch";
                    st.state = WatchState::Connected;
                    st.last_contact_at = Some(Instant::now());
                }
            }
            Err(e) => {
                {
                    let mut st = discovery
                        .watch_status
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    st.state = WatchState::Degraded;
                }
                let sleep_dur = compute_watch_backoff(opts, attempt);
                tracing::warn!(
                    error = %e,
                    attempt,
                    backoff_ms = sleep_dur.as_millis() as u64,
                    "registry watch 失败，保留旧快照只读降级，等待退避重连"
                );
                attempt = attempt.saturating_add(1);

                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow_and_update() {
                            tracing::info!("registry watch 退避期间收到关停信号，退出");
                            return;
                        }
                    }
                    _ = tokio::time::sleep(sleep_dur) => {}
                }
            }
        }
    }
}

/// 后台刷新循环：失败只告警，不中断服务（降级到旧快照）。
///
/// 通过 `shutdown` 通道实现优雅退出（开发规范第 3.3 节），
/// 风格与 velox-demo/provider 的 lifecycle 一致：`watch` 广播 + `changed()` 感知。
pub async fn run_poller(
    discovery: Arc<Discovery>,
    interval: Duration,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow_and_update() {
                    tracing::info!("快照刷新任务收到关停信号，退出");
                    return;
                }
            }
            _ = ticker.tick() => {
                match discovery.refresh().await {
                    Ok(n) => tracing::debug!(instances = n, "registry snapshot refreshed"),
                    Err(e) => tracing::warn!(error = %e, "registry unreachable, serving stale snapshot"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_discovery() -> Discovery {
        let http = reqwest::Client::new();
        Discovery::new("http://127.0.0.1:1".to_string(), http)
    }

    #[test]
    fn pick_on_empty_snapshot_is_none() {
        assert!(empty_discovery().pick("svc-a").is_none());
    }

    #[test]
    fn round_robin_cycles_instances() {
        let discovery = empty_discovery();
        let endpoints: Vec<Endpoint> = (0..3)
            .map(|i| Endpoint {
                instance_id: Uuid::new_v4(),
                address: format!("10.0.0.{i}"),
                port: 9000,
            })
            .collect();
        let snapshot = Arc::new(Snapshot {
            services: BTreeMap::from([("svc-a".to_string(), endpoints)]),
            fetched_at: Some(Instant::now()),
        });
        *discovery.snapshot.write().unwrap() = snapshot;

        let mut picked = Vec::new();
        for _ in 0..6 {
            picked.push(discovery.pick("svc-a").unwrap().address);
        }
        // 3 实例轮询 6 次：每个地址恰好出现 2 次
        for i in 0..3 {
            assert_eq!(
                picked
                    .iter()
                    .filter(|a| **a == format!("10.0.0.{i}"))
                    .count(),
                2
            );
        }
    }

    #[test]
    fn peek_distinguishes_two_absence_states() {
        // N-2/TC-06：服务不存在（found=false）与服务存在但实例为空（found=true 且 0 实例）
        let discovery = empty_discovery();
        let snapshot = Arc::new(Snapshot {
            services: BTreeMap::from([("svc-empty".to_string(), Vec::new())]),
            fetched_at: Some(Instant::now()),
        });
        discovery.install_snapshot(snapshot);

        let missing = discovery.peek("svc-missing");
        assert!(!missing.found);
        assert_eq!(missing.healthy_instances, 0);
        assert!(missing.selected.is_none());

        let empty = discovery.peek("svc-empty");
        assert!(empty.found, "服务名存在时应 found=true");
        assert_eq!(empty.healthy_instances, 0);
        assert!(empty.selected.is_none());
    }

    #[test]
    fn peek_does_not_advance_round_robin_cursor() {
        // AC-5/FR-6：peek×10 零推进——若 peek 推进游标，第二次 pick 必错位
        let discovery = empty_discovery();
        let endpoints: Vec<Endpoint> = (1..=2)
            .map(|i| Endpoint {
                instance_id: Uuid::new_v4(),
                address: format!("10.0.0.{i}"),
                port: 9000,
            })
            .collect();
        let snapshot = Arc::new(Snapshot {
            services: BTreeMap::from([("svc-a".to_string(), endpoints)]),
            fetched_at: Some(Instant::now()),
        });
        discovery.install_snapshot(snapshot);

        // 基线：pick → A（游标 0 → 1）
        assert_eq!(discovery.pick("svc-a").unwrap().address, "10.0.0.1");
        for _ in 0..10 {
            let peek = discovery.peek("svc-a");
            assert_eq!(
                peek.selected.as_ref().unwrap().address,
                "10.0.0.2",
                "peek 应按当前游标（load 不 fetch_add）预览 B"
            );
            assert!(peek.found);
            assert_eq!(peek.healthy_instances, 2);
        }
        // peek 十次零推进：游标仍为 1，下一次 pick 必为 B
        assert_eq!(discovery.pick("svc-a").unwrap().address, "10.0.0.2");
    }

    #[test]
    fn peek_returns_atomic_snapshot_view() {
        // E-9：peek 返回的 snapshot 即注入的那份 Arc（原子视图）
        let discovery = empty_discovery();
        let endpoints = vec![Endpoint {
            instance_id: Uuid::new_v4(),
            address: "10.0.0.1".to_string(),
            port: 9000,
        }];
        let snapshot = Arc::new(Snapshot {
            services: BTreeMap::from([("svc-a".to_string(), endpoints)]),
            fetched_at: Some(Instant::now()),
        });
        discovery.install_snapshot(Arc::clone(&snapshot));

        let peek = discovery.peek("svc-a");
        assert!(Arc::ptr_eq(&peek.snapshot, &snapshot));
        assert_eq!(peek.snapshot.age_secs(), snapshot.age_secs());
    }

    #[test]
    fn parse_weight_handles_boundaries_and_invalid_values() {
        // 缺失回退 1
        assert_eq!(parse_weight(&BTreeMap::new()), 1);

        let with = |v: &str| BTreeMap::from([("weight".to_string(), v.to_string())]);
        // 0 / 负数 / 非法字符串 / >100 均回退 1
        assert_eq!(parse_weight(&with("")), 1);
        assert_eq!(parse_weight(&with("0")), 1);
        assert_eq!(parse_weight(&with("-5")), 1);
        assert_eq!(parse_weight(&with("abc")), 1);
        assert_eq!(parse_weight(&with("101")), 1);
        assert_eq!(parse_weight(&with("999")), 1);

        // 合法 1..=100 生效
        assert_eq!(parse_weight(&with("1")), 1);
        assert_eq!(parse_weight(&with("3")), 3);
        assert_eq!(parse_weight(&with("50")), 50);
        assert_eq!(parse_weight(&with("100")), 100);
    }

    #[test]
    fn smooth_wrr_distributes_3_to_1_smoothly() {
        let discovery = empty_discovery();
        let id_a = Uuid::new_v4();
        let id_b = Uuid::new_v4();
        let endpoints = vec![
            Endpoint {
                instance_id: id_a,
                address: "10.0.0.1".to_string(),
                port: 9000,
            },
            Endpoint {
                instance_id: id_b,
                address: "10.0.0.2".to_string(),
                port: 9000,
            },
        ];
        discovery.install_snapshot(Arc::new(Snapshot {
            services: BTreeMap::from([("svc-wrr".to_string(), endpoints)]),
            fetched_at: Some(Instant::now()),
        }));
        discovery.set_instance_weights(HashMap::from([(id_a, 3), (id_b, 1)]));

        let excluded = HashSet::new();
        let mut seq = Vec::new();
        for _ in 0..8 {
            let (ep, _guard) = discovery
                .pick_with_policy(
                    "svc-wrr",
                    LoadBalancerStrategy::WeightedRoundRobin,
                    &excluded,
                    |eps| eps.to_vec(),
                )
                .expect("wrr should pick an endpoint");
            seq.push(ep.address);
        }

        // Nginx Smooth WRR 3:1 两轮平滑序列：A, A, B, A, A, A, B, A（6 次 A、2 次 B）
        assert_eq!(
            seq,
            vec![
                "10.0.0.1", "10.0.0.1", "10.0.0.2", "10.0.0.1", "10.0.0.1", "10.0.0.1", "10.0.0.2",
                "10.0.0.1",
            ]
        );
    }

    #[test]
    fn least_connections_avoids_busy_instance_and_breaks_ties() {
        let discovery = empty_discovery();
        let id_a = Uuid::new_v4();
        let id_b = Uuid::new_v4();
        let endpoints = vec![
            Endpoint {
                instance_id: id_a,
                address: "10.0.0.1".to_string(),
                port: 9000,
            },
            Endpoint {
                instance_id: id_b,
                address: "10.0.0.2".to_string(),
                port: 9000,
            },
        ];
        discovery.install_snapshot(Arc::new(Snapshot {
            services: BTreeMap::from([("svc-lc".to_string(), endpoints)]),
            fetched_at: Some(Instant::now()),
        }));

        let excluded = HashSet::new();
        // 首次平局选出 A 并保持在途 guard
        let (ep1, guard_a1) = discovery
            .pick_with_policy(
                "svc-lc",
                LoadBalancerStrategy::LeastConnections,
                &excluded,
                |eps| eps.to_vec(),
            )
            .unwrap();
        assert_eq!(ep1.instance_id, id_a);

        // A 持有 1 个在途连接，后续 4 次（每次立即释放）必须全部避开 A 命中 B
        for _ in 0..4 {
            let (ep, guard) = discovery
                .pick_with_policy(
                    "svc-lc",
                    LoadBalancerStrategy::LeastConnections,
                    &excluded,
                    |eps| eps.to_vec(),
                )
                .unwrap();
            assert_eq!(
                ep.instance_id, id_b,
                "least_connections 应避开高 in-flight 实例 A"
            );
            drop(guard);
        }

        // 释放 A 的在途连接后两者均为 0，连续 4 次平局打破应均匀落到 A 与 B（各 2 次）
        drop(guard_a1);
        let mut counts = HashMap::new();
        for _ in 0..4 {
            let (ep, guard) = discovery
                .pick_with_policy(
                    "svc-lc",
                    LoadBalancerStrategy::LeastConnections,
                    &excluded,
                    |eps| eps.to_vec(),
                )
                .unwrap();
            *counts.entry(ep.instance_id).or_insert(0usize) += 1;
            drop(guard);
        }
        assert_eq!(counts.get(&id_a).copied().unwrap_or(0), 2);
        assert_eq!(counts.get(&id_b).copied().unwrap_or(0), 2);
    }

    #[test]
    fn snapshot_update_cleans_offline_inflight_and_invokes_hook() {
        let discovery = empty_discovery();
        let id_a = Uuid::new_v4();
        let id_b = Uuid::new_v4();

        let hook_seen = Arc::new(Mutex::new(Vec::<HashMap<String, HashSet<Uuid>>>::new()));
        let hook_seen_clone = Arc::clone(&hook_seen);
        discovery.set_snapshot_hook(Arc::new(move |active| {
            hook_seen_clone
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(active.clone());
        }));

        discovery.install_snapshot(Arc::new(Snapshot {
            services: BTreeMap::from([(
                "svc".to_string(),
                vec![
                    Endpoint {
                        instance_id: id_a,
                        address: "10.0.0.1".to_string(),
                        port: 9000,
                    },
                    Endpoint {
                        instance_id: id_b,
                        address: "10.0.0.2".to_string(),
                        port: 9000,
                    },
                ],
            )]),
            fetched_at: Some(Instant::now()),
        }));

        // 触发两次选例让 inflight 表记录 id_a / id_b
        let excluded = HashSet::new();
        let _ =
            discovery.pick_with_policy("svc", LoadBalancerStrategy::RoundRobin, &excluded, |e| {
                e.to_vec()
            });
        let _ =
            discovery.pick_with_policy("svc", LoadBalancerStrategy::RoundRobin, &excluded, |e| {
                e.to_vec()
            });
        assert_eq!(discovery.inflight.read().unwrap().len(), 2);

        // 仅保留 id_b 后，离线实例 id_a 应从 inflight 清理，且 hook 收到最新集合
        discovery.install_snapshot(Arc::new(Snapshot {
            services: BTreeMap::from([(
                "svc".to_string(),
                vec![Endpoint {
                    instance_id: id_b,
                    address: "10.0.0.2".to_string(),
                    port: 9000,
                }],
            )]),
            fetched_at: Some(Instant::now()),
        }));
        {
            let inflight = discovery.inflight.read().unwrap();
            assert!(!inflight.contains_key(&id_a));
            assert!(inflight.contains_key(&id_b));
        }
        let recorded = hook_seen.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[1].get("svc"), Some(&HashSet::from([id_b])));
    }

    #[test]
    fn metadata_cache_exposes_entries_and_cleans_offline_instances() {
        let discovery = empty_discovery();
        let id_a = Uuid::new_v4();
        let id_b = Uuid::new_v4();

        discovery.install_snapshot(Arc::new(Snapshot {
            services: BTreeMap::from([(
                "svc".to_string(),
                vec![
                    Endpoint {
                        instance_id: id_a,
                        address: "10.0.0.1".to_string(),
                        port: 9000,
                    },
                    Endpoint {
                        instance_id: id_b,
                        address: "10.0.0.2".to_string(),
                        port: 9000,
                    },
                ],
            )]),
            fetched_at: Some(Instant::now()),
        }));
        discovery.set_instance_metadata(HashMap::from([
            (
                id_a,
                BTreeMap::from([("zone".to_string(), "az-a".to_string())]),
            ),
            (
                id_b,
                BTreeMap::from([("zone".to_string(), "az-b".to_string())]),
            ),
        ]));

        assert_eq!(
            discovery
                .instance_metadata(id_a)
                .and_then(|m| m.get("zone").cloned()),
            Some("az-a".to_string())
        );
        assert_eq!(discovery.all_metadata().len(), 2);

        // 移除 id_a 后，on_snapshot_installed 应同步清理离线实例的 metadata
        discovery.install_snapshot(Arc::new(Snapshot {
            services: BTreeMap::from([(
                "svc".to_string(),
                vec![Endpoint {
                    instance_id: id_b,
                    address: "10.0.0.2".to_string(),
                    port: 9000,
                }],
            )]),
            fetched_at: Some(Instant::now()),
        }));
        assert!(discovery.instance_metadata(id_a).is_none());
        assert_eq!(
            discovery
                .instance_metadata(id_b)
                .and_then(|m| m.get("zone").cloned()),
            Some("az-b".to_string())
        );
        assert_eq!(discovery.all_metadata().len(), 1);
    }
}
