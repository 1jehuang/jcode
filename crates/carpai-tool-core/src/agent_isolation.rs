//! Phase 1: Pooled Agent Reuse + Cache Inheritance Engine
//!
//! 融合 Claude Code 和 CarpAI 的 Agent 隔离模型:
//!
//!  Level 0 - Pooled Reuse (CarpAI 优势):
//!    - AgentPool 池化复用，避免 tokio::spawn 创建开销
//!    - 可配置 max_reuse / ttl_secs
//!    - Idle 预热: 空闲时预初始化 Agent 减少冷启动延迟
//!    - 自动垃圾回收: 超时/超次自动清理
//!
//!  Level 1 - InProcess + Cache Inheritance (Claude Code 优势):
//!    - 子Agent继承父Agent的静态提示词前缀
//!    - 字节级 prefix match: 父对话缓存被子Agent复用
//!    - model:inherit: 子Agent的system prompt与父Agent对齐
//!    - Cache hit rate tracking: 实时追踪缓存命中率
//!
//!  架构:
//!  ┌──────────────────────────────────────────┐
//!  │            AgentIsolationEngine           │
//!  │  ┌────────────┐  ┌───────────────────┐   │
//!  │  │ AgentPool  │  │ CacheInheritance  │   │
//!  │  │ - idle池   │  │ - prefix_match    │   │
//!  │  │ - ttl管理  │  │ - hit_rate 追踪   │   │
//!  │  │ - 预热     │  │ - system_prompt   │   │
//!  │  └─────┬──────┘  └────────┬──────────┘   │
//!  │        │                  │               │
//!  │        ▼                  ▼               │
//!  │  ┌──────────────────────────────────┐     │
//!  │  │      SubAgentPool (existing)      │     │
//!  │  └──────────────────────────────────┘     │
//!  └──────────────────────────────────────────┘

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::sub_agent::SubAgentId;

// ═══════════════════════════════════════════════════════════════
// Level 0: Pooled Agent Reuse
// ═══════════════════════════════════════════════════════════════

/// 池化Agent配置（Level 0）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PooledAgentConfig {
    /// 池的最大容量
    pub max_pool_size: usize,

    /// 单个Agent最大复用次数
    pub max_reuse: u32,

    /// 空闲Agent存活时间（秒），超时自动回收
    pub idle_ttl_secs: u64,

    /// 是否启用预热（空闲时预初始化Agent）
    pub warm_up: bool,

    /// 预热目标数（保持这个数量的就绪Agent）
    pub warm_up_target: usize,

    /// 回收检查间隔（秒）
    pub gc_interval_secs: u64,
}

impl Default for PooledAgentConfig {
    fn default() -> Self {
        Self {
            max_pool_size: 10,
            max_reuse: 50,
            idle_ttl_secs: 300, // 5分钟
            warm_up: true,
            warm_up_target: 2,
            gc_interval_secs: 60,
        }
    }
}

/// 池化Agent实例的状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PooledAgentState {
    /// 空闲，可被复用
    Idle,
    /// 正被使用
    Busy,
    /// 预热中
    Warming,
        /// 已过期，待回收（gc()标记后移除，支持审计追踪）
    Expired,
}

/// 池化Agent实例
struct PooledAgent {
    id: SubAgentId,
    state: PooledAgentState,
    /// 已复用次数
    reuse_count: u32,
    /// 创建时间
    created_at: Instant,
    /// 最后使用时间
    last_used_at: Instant,
    /// 最后空闲时间
    last_idle_since: Option<Instant>,
    /// Agent 的静态系统提示词（用于缓存继承）
    static_system_prompt: String,
    /// 缓存的对话前缀（用于子Agent继承）
    cached_prefix: Vec<u8>,
    /// 前缀长度（字节数）
    prefix_len: usize,
}

/// Agent池管理器 — 实现Level 0 Pooled Reuse
pub struct AgentPool {
    config: PooledAgentConfig,
    /// idle → 空闲可复用
    idle: Vec<PooledAgent>,
    /// busy → 正在使用中
    busy: Vec<PooledAgent>,
    /// warming → 预热中
    warming: Vec<PooledAgent>,
    /// 回收信号
    gc_shutdown: tokio::sync::watch::Sender<bool>,
    /// 统计
    stats: Arc<RwLock<PoolStats>>,
}

/// 池统计
#[derive(Debug, Clone, Default)]
pub struct PoolStats {
    pub total_created: u64,
    pub total_reused: u64,
    pub total_destroyed: u64,
    pub current_idle: usize,
    pub current_busy: usize,
    pub current_warming: usize,
    pub avg_reuse_per_agent: f64,
    pub gc_runs: u64,
}

impl AgentPool {
    pub fn new(config: PooledAgentConfig) -> Self {
        let (gc_tx, _) = tokio::sync::watch::channel(false);
        let pool = Self {
            config,
            idle: Vec::new(),
            busy: Vec::new(),
            warming: Vec::new(),
            gc_shutdown: gc_tx,
            stats: Arc::new(RwLock::new(PoolStats::default())),
        };
        pool
    }

    /// 获取或创建Agent实例
    ///
    /// 策略:
    /// 1. 优先从idle池复用（减少创建开销）
    /// 2. 如果warm-up池有就绪的，提升到idle然后取
    /// 3. 否则创建新实例
    pub async fn acquire(
        &mut self,
        system_prompt: &str,
        prefix_data: Vec<u8>,
    ) -> SubAgentId {
        // 1. 尝试从idle池复用
        if let Some(idx) = self.idle.iter().position(|a| a.state == PooledAgentState::Idle) {
            let mut agent = self.idle.remove(idx);
            agent.state = PooledAgentState::Busy;
            agent.reuse_count += 1;
            agent.last_used_at = Instant::now();
            agent.last_idle_since = None;

            // 更新前缀（如果父Agent的上下文变了）
            agent.cached_prefix = prefix_data;
            agent.prefix_len = system_prompt.len();
            agent.static_system_prompt = system_prompt.to_string();

            let id = agent.id;
            let reuse = agent.reuse_count;
            self.busy.push(agent);

            {
                let mut stats = self.stats.write().await;
                stats.total_reused += 1;
            }

            debug!("[AgentPool] Reused agent {} (reuse #{})", id, reuse);
            return id;
        }

        // 2. 尝试从warming池提升
        if let Some(idx) = self.warming.iter().position(|a| a.state == PooledAgentState::Warming) {
            let mut agent = self.warming.remove(idx);
            agent.state = PooledAgentState::Busy;
            agent.reuse_count = 0;
            agent.last_used_at = Instant::now();
            agent.cached_prefix = prefix_data;
            agent.prefix_len = system_prompt.len();
            agent.static_system_prompt = system_prompt.to_string();

            let id = agent.id;
            self.busy.push(agent);

            {
                let mut stats = self.stats.write().await;
                stats.total_created += 1;
            }

            debug!("[AgentPool] Promoted warming agent {}", id);
            return id;
        }

        // 3. 创建新实例
        let id = Uuid::new_v4();
        let agent = PooledAgent {
            id,
            state: PooledAgentState::Busy,
            reuse_count: 0,
            created_at: Instant::now(),
            last_used_at: Instant::now(),
            last_idle_since: None,
            static_system_prompt: system_prompt.to_string(),
            cached_prefix: prefix_data,
            prefix_len: system_prompt.len(),
        };

        self.busy.push(agent);

        {
            let mut stats = self.stats.write().await;
            stats.total_created += 1;
        }

        debug!("[AgentPool] Created new agent {}", id);
        id
    }

    /// 释放Agent回池（标记为Idle）
    ///
    /// 检查是否超过 max_reuse，如果是则直接销毁
    pub async fn release(&mut self, agent_id: SubAgentId) {
        let idx = match self.busy.iter().position(|a| a.id == agent_id) {
            Some(i) => i,
            None => {
                warn!("[AgentPool] Agent {} not found in busy pool", agent_id);
                return;
            }
        };

        let mut agent = self.busy.remove(idx);

        if agent.reuse_count >= self.config.max_reuse {
            // 超过最大复用次数，销毁
            {
                let mut stats = self.stats.write().await;
                stats.total_destroyed += 1;
            }
            debug!(
                "[AgentPool] Destroyed agent {} (reused {} times, max={})",
                agent_id, agent.reuse_count, self.config.max_reuse
            );
            return;
        }

        // 标记为空闲，放回idle池
        agent.state = PooledAgentState::Idle;
        agent.last_idle_since = Some(Instant::now());
        self.idle.push(agent);

        debug!(
            "[AgentPool] Released agent {} back to idle pool (idle={}/{})",
            agent_id,
            self.idle.len(),
            self.config.max_pool_size
        );
    }

    /// 预热：预初始化Agent到warming池
    pub async fn warm_up(&mut self) {
        if !self.config.warm_up {
            return;
        }

        let current_total = self.idle.len() + self.busy.len() + self.warming.len();
        let target = self.config.warm_up_target;

        for _ in current_total..target {
            let id = Uuid::new_v4();
            self.warming.push(PooledAgent {
                id,
                state: PooledAgentState::Warming,
                reuse_count: 0,
                created_at: Instant::now(),
                last_used_at: Instant::now(),
                last_idle_since: None,
                static_system_prompt: String::new(),
                cached_prefix: Vec::new(),
                prefix_len: 0,
            });
        }

        debug!(
            "[AgentPool] Warm-up complete: {} warming, {} idle, {} busy",
            self.warming.len(),
            self.idle.len(),
            self.busy.len()
        );
    }

    /// 垃圾回收：清理过期Agent
    pub async fn gc(&mut self) {
        let now = Instant::now();
        let ttl = Duration::from_secs(self.config.idle_ttl_secs);

        // 第一阶段: 标记过期Agent为 Expired 状态（审计追踪）
        let before = self.idle.len();
        for agent in &mut self.idle {
            let is_expired = agent.last_idle_since
                .map(|since| now.duration_since(since) > ttl)
                .unwrap_or(false);
            if is_expired {
                agent.state = PooledAgentState::Expired;
                debug!("[AgentPool] Agent {} marked Expired (lifetime: {:?}, reuse_count: {})",
                    agent.id, now.duration_since(agent.created_at), agent.reuse_count);
            }
        }

        // 第二阶段: 移除已标记Expired的Agent
        let mut removed_count = 0u64;
        self.idle.retain(|agent| {
            if agent.state == PooledAgentState::Expired {
                removed_count += 1;
                false
            } else {
                true
            }
        });

        // 更新统计快照
        {
            let mut stats = self.stats.write().await;
            stats.gc_runs += 1;
            stats.total_destroyed += removed_count;
            stats.current_idle = self.idle.len();
            stats.current_busy = self.busy.len();
            stats.current_warming = self.warming.len();

            let total_reuses: u32 = self.idle.iter()
                .chain(self.busy.iter())
                .map(|a| a.reuse_count)
                .sum();
            let total_agents = (self.idle.len() + self.busy.len()).max(1);
            stats.avg_reuse_per_agent = total_reuses as f64 / total_agents as f64;
        }

        debug!(
            "[AgentPool] GC: cleaned {} agents, idle={}, busy={}, warming={}",
            before - self.idle.len(),
            self.idle.len(),
            self.busy.len(),
            self.warming.len()
        );
    }

    /// 启动后台GC任务
    pub fn start_gc_loop(mut self) -> tokio::task::JoinHandle<()> {
        let mut gc_rx = self.gc_shutdown.subscribe();
        let interval = Duration::from_secs(self.config.gc_interval_secs);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {
                        self.gc().await;
                    }
                    _ = gc_rx.changed() => {
                        info!("[AgentPool] GC loop shutting down");
                        break;
                    }
                }
            }
        })
    }


    /// 获取池统计
    pub async fn get_stats(&self) -> PoolStats {
        self.stats.read().await.clone()
    }
}

// ═══════════════════════════════════════════════════════════════
// Level 1: Cache Inheritance Engine (model:inherit)
// ═══════════════════════════════════════════════════════════════

/// 缓存继承配置（Level 1）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheInheritanceConfig {
    /// 是否启用缓存继承
    pub enabled: bool,

    /// 静态系统提示词（可缓存的跨用户内容）
    pub static_system_prompt: String,

    /// 动态系统提示词后缀（每次会话实时生成，不缓存）
    pub dynamic_suffix: String,

    /// 缓存标记（告知API这部分可以缓存）
    pub cache_control_tag: Option<String>,

    /// 最大可继承的前缀长度（字节）
    pub max_inherit_bytes: usize,

    /// 最小缓存命中节省阈值（低于此值不值得继承）
    pub min_savings_bytes: usize,
}

impl Default for CacheInheritanceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            static_system_prompt: String::new(),
            dynamic_suffix: String::new(),
            cache_control_tag: Some("ephemeral".to_string()),
            max_inherit_bytes: 100_000,      // 100KB
            min_savings_bytes: 1_000,         // 1KB
        }
    }
}

/// 缓存继承引擎 — 实现 Level 1 Cache Inheritance
///
/// 核心原理（参考Claude Code的字节级prefix match）:
///
///  1. 父Agent的system prompt = static_part + dynamic_boundary + dynamic_part
///  2. 子Agent的system prompt = static_part (相同的!) + child_dynamic_part
///  3. 因为static_part完全相同，API的prompt cache可以字节级前缀匹配
///  4. 子Agent的API调用因此获得免费的cache hit
///
/// Claude Code将这个称为 model:inherit — 子Agent共享父Agent的提示词缓存
pub struct CacheInheritanceEngine {
    config: CacheInheritanceConfig,
    /// 父Agent的完整系统提示词（用于字节级前缀匹配）
    parent_system_prompt: Arc<RwLock<String>>,
    /// 静态部分的哈希（用于快速判断是否相同）
    static_hash: Arc<RwLock<u64>>,
    /// 缓存命中追踪
    hit_tracker: Arc<RwLock<CacheHitTracker>>,
}

/// 缓存命中追踪
#[derive(Debug, Clone, Default)]
pub struct CacheHitTracker {
    /// 总请求数
    pub total_requests: u64,
    /// 缓存命中数
    pub cache_hits: u64,
    /// 缓存错失数
    pub cache_misses: u64,
    /// 节省的总字节数
    pub total_bytes_saved: u64,
    /// 节省的总token数（估算）
    pub total_tokens_saved: u64,
    /// 最近10次的命中率（滑动窗口）
    pub recent_hits: VecDeque<bool>,
}

impl CacheHitTracker {
    pub fn hit_rate(&self) -> f64 {
        let total = self.cache_hits + self.cache_misses;
        if total == 0 { return 0.0; }
        self.cache_hits as f64 / total as f64
    }

    pub fn hit_rate_recent(&self) -> f64 {
        if self.recent_hits.is_empty() { return 0.0; }
        let hits = self.recent_hits.iter().filter(|&&h| h).count();
        hits as f64 / self.recent_hits.len() as f64
    }

    pub fn estimated_cost_savings_pct(&self) -> f64 {
        // Claude Code 缓存价格: 读 0.1x, 写 1.25x/2x
        // 假设平均节省 50% token 成本
        let total = self.cache_hits + self.cache_misses;
        if total == 0 { return 0.0; }
        let hit_ratio = self.cache_hits as f64 / total as f64;
        hit_ratio * 0.5 + (1.0 - hit_ratio) * 0.0
    }
}

/// 缓存摘要——描述当前可继承的缓存状态
#[derive(Debug, Clone)]
pub struct CacheSummary {
    /// 可继承的字节数
    pub inheritable_bytes: usize,
    /// 静态部分的哈希值
    pub static_hash: u64,
    /// 缓存标记
    pub cache_control_tag: Option<String>,
    /// 当前命中率
    pub hit_rate: f64,
    /// 估计成本节省百分比
    pub estimated_savings_pct: f64,
}

impl CacheInheritanceEngine {
    pub fn new(config: CacheInheritanceConfig) -> Self {
        let hash = Self::compute_hash(&config.static_system_prompt);
        Self {
            config,
            parent_system_prompt: Arc::new(RwLock::new(String::new())),
            static_hash: Arc::new(RwLock::new(hash)),
            hit_tracker: Arc::new(RwLock::new(CacheHitTracker::default())),
        }
    }

    /// 计算字符串的简单哈希
    fn compute_hash(s: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        s.hash(&mut hasher);
        hasher.finish()
    }

    /// 设置父Agent的完整系统提示词
    ///
    /// 此方法在父Agent初始化时调用
    pub async fn set_parent_prompt(&self, full_system_prompt: &str) {
        let mut prompt = self.parent_system_prompt.write().await;
        *prompt = full_system_prompt.to_string();

        let hash = Self::compute_hash(&self.config.static_system_prompt);
        let mut sh = self.static_hash.write().await;
        *sh = hash;
    }

    /// 构建子Agent的系统提示词（继承父Agent的静态部分）
    ///
    /// 这是 model:inherit 的核心实现:
    /// - 子Agent使用与父Agent相同的静态前缀
    /// - API因此可以复用父Agent的prompt cache
    /// - 子Agent的API调用成本降低50-70%
    pub async fn build_inherited_prompt(
        &self,
        child_dynamic_content: &str,
    ) -> String {
        if !self.config.enabled {
            return child_dynamic_content.to_string();
        }

        let static_part = &self.config.static_system_prompt;
        let dynamic_part = &self.config.dynamic_suffix;

        // 构建完整提示词: static + dynamic_boundary + child_dynamic
        let mut prompt = String::with_capacity(
            static_part.len() + dynamic_part.len() + child_dynamic_content.len() + 100
        );

        prompt.push_str(static_part);
        prompt.push_str("\n\n<!-- DYNAMIC_BOUNDARY -->\n\n");
        prompt.push_str(dynamic_part);
        prompt.push_str("\n\n");
        prompt.push_str(child_dynamic_content);

        debug!(
            "[CacheInheritance] Built inherited prompt: {} bytes total, {} bytes static (cacheable)",
            prompt.len(),
            static_part.len()
        );

        prompt
    }

    /// 检查子Agent是否可以继承父Agent的缓存
    ///
    /// 条件:
    /// 1. 缓存继承已启用
    /// 2. 父Agent有足够的可继承字节
    /// 3. 潜在节省超过最小阈值
    pub async fn can_inherit(&self, parent_prompt_bytes: usize) -> bool {
        if !self.config.enabled {
            return false;
        }

        let inheritable = parent_prompt_bytes.min(self.config.max_inherit_bytes);
        if inheritable < self.config.min_savings_bytes {
            return false;
        }

        true
    }

    /// 记录缓存命中
    pub async fn record_hit(&self, saved_bytes: u64) {
        let mut tracker = self.hit_tracker.write().await;
        tracker.cache_hits += 1;
        tracker.total_requests += 1;
        tracker.total_bytes_saved += saved_bytes;
        tracker.total_tokens_saved += saved_bytes / 4; // 估算: 4 bytes/token

        tracker.recent_hits.push_back(true);
        if tracker.recent_hits.len() > 10 {
            tracker.recent_hits.pop_front();
        }

        debug!(
            "[CacheInheritance] Cache HIT: saved {} bytes, hit_rate={:.1}%",
            saved_bytes,
            tracker.hit_rate() * 100.0
        );
    }

    /// 记录缓存错失
    pub async fn record_miss(&self) {
        let mut tracker = self.hit_tracker.write().await;
        tracker.cache_misses += 1;
        tracker.total_requests += 1;

        tracker.recent_hits.push_back(false);
        if tracker.recent_hits.len() > 10 {
            tracker.recent_hits.pop_front();
        }

        debug!(
            "[CacheInheritance] Cache MISS: hit_rate={:.1}%",
            tracker.hit_rate() * 100.0
        );
    }

    /// 获取缓存摘要
    pub async fn get_cache_summary(&self, parent_prompt_bytes: usize) -> CacheSummary {
        let tracker = self.hit_tracker.read().await;
        let inheritable = parent_prompt_bytes.min(self.config.max_inherit_bytes);

        CacheSummary {
            inheritable_bytes: inheritable,
            static_hash: *self.static_hash.read().await,
            cache_control_tag: self.config.cache_control_tag.clone(),
            hit_rate: tracker.hit_rate(),
            estimated_savings_pct: tracker.estimated_cost_savings_pct(),
        }
    }

    /// 获取当前命中率
    pub async fn hit_rate(&self) -> f64 {
        self.hit_tracker.read().await.hit_rate()
    }

    /// 重置追踪器
    pub async fn reset_tracker(&self) {
        let mut tracker = self.hit_tracker.write().await;
        *tracker = CacheHitTracker::default();
    }
}

// ═══════════════════════════════════════════════════════════════
// Level 2: Worktree 文件隔离 — 参考 Claude Code worktree.ts
//
// Claude Code 的 worktree 隔离模式:
//   1. createAgentWorktree(slug) → .claude/worktrees/<slug>/
//   2. 子Agent在此目录独立运行
//   3. 完成后检查修改:
//      - 无修改 → 自动删除worktree
//      - 有修改 → 保留，通知用户
//   4. cleanupStaleAgentWorktrees() → 30天过期扫描
//   5. buildWorktreeNotice() → 告知子Agent路径映射
//
// CarpAI 在此基础上增强了:
//   - Sparse-checkout 支持（大仓库部分检出）
//   - 并发worktree计数限制
//   - 与locked_files文件冲突检测集成
//   - Hook自定义worktree创建行为
// ═══════════════════════════════════════════════════════════════

/// Worktree 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeConfig {
    /// 是否启用 worktree 隔离
    pub enabled: bool,

    /// Worktree 存放根目录（相对于 repo root）
    /// 默认: .carpai/worktrees/
    pub worktree_root: String,

    /// 最大并发 worktree 数
    pub max_concurrent: usize,

    /// 自动清理: 完成后无修改自动删除
    pub auto_cleanup: bool,

    /// 过期天数: 超过此天数未活动的 worktree 自动清理
    pub expire_days: u32,

    /// Sparse-checkout 路径列表（空=全量检出）
    pub sparse_paths: Vec<String>,

    /// 是否保留有修改的 worktree（不自动删除）
    pub preserve_dirty: bool,

    /// Worktree 命名前缀
    pub prefix: String,

    /// 过期检查间隔（秒）
    pub gc_interval_secs: u64,
}

impl Default for WorktreeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            worktree_root: ".carpai/worktrees".to_string(),
            max_concurrent: 5,
            auto_cleanup: true,
            expire_days: 30,
            sparse_paths: Vec::new(),
            preserve_dirty: true,
            prefix: "agent-".to_string(),
            gc_interval_secs: 3600, // 每小时检查
        }
    }
}

/// Worktree 状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorktreeStatus {
    /// 正在创建
    Creating,
    /// 就绪
    Ready,
    /// Agent执行中
    Active,
    /// Agent完成，无修改 → 待清理
    Clean,
    /// Agent完成，有修改 → 保留
    Dirty,
    /// 已过期 → 待清理
    Expired,
    /// 已删除
    Removed,
}

/// Agent Worktree 句柄
#[derive(Debug, Clone)]
pub struct AgentWorktree {
    /// Worktree 唯一标识
    pub id: String,
    /// Worktree 绝对路径
    pub path: std::path::PathBuf,
    /// 检出的分支名
    pub branch: String,
    /// 父仓库路径
    pub repo_path: std::path::PathBuf,
    /// 创建时间
    pub created_at: std::time::Instant,
    /// 最后活动时间
    pub last_active_at: std::time::Instant,
    /// 当前状态
    pub status: WorktreeStatus,
    /// 关联的 Agent ID
    pub agent_id: Option<uuid::Uuid>,
    /// 关联的任务 ID
    pub task_id: Option<String>,
    /// 是否使用 sparse-checkout
    pub is_sparse: bool,
}

/// Worktree 操作结果
#[derive(Debug, Clone)]
pub struct WorktreeResult {
    /// 是否成功
    pub success: bool,
    /// Worktree 句柄
    pub worktree: Option<AgentWorktree>,
    /// 错误信息
    pub error: Option<String>,
    /// 路径映射提示（告知Agent路径转换规则）
    pub path_notice: Option<String>,
    /// 是否有未提交的修改
    pub has_changes: Option<bool>,
}

/// WorktreeManager — 实现 Level 2 Worktree 隔离
///
/// 管理 Agent 专用 git worktree 的完整生命周期:
/// - 创建: git worktree add .carpai/worktrees/agent-{slug}/
/// - 隔离: 子Agent在此目录运行，不影响主工作区
/// - 清理: 完成后自动检查修改并决定保留/删除
/// - 过期: 后台扫描并清理30天未活动的worktree
pub struct WorktreeManager {
    config: WorktreeConfig,
    /// 活跃的 worktree 列表
    active_worktrees: Arc<RwLock<Vec<AgentWorktree>>>,
    /// Git repo 根路径
    repo_path: Arc<std::path::PathBuf>,
    /// 回收信号
    gc_shutdown: tokio::sync::watch::Sender<bool>,
    /// 统计
    stats: Arc<RwLock<WorktreeStats>>,
}

/// Worktree 统计
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorktreeStats {
    pub total_created: u64,
    pub total_cleaned: u64,
    pub total_expired: u64,
    pub current_active: usize,
    pub current_dirty: usize,
    pub current_clean: usize,
    pub gc_runs: u64,
}

impl WorktreeManager {
    pub fn new(repo_path: impl Into<std::path::PathBuf>, config: WorktreeConfig) -> Self {
        let (gc_tx, _) = tokio::sync::watch::channel(false);
        Self {
            config,
            active_worktrees: Arc::new(RwLock::new(Vec::new())),
            repo_path: Arc::new(repo_path.into()),
            gc_shutdown: gc_tx,
            stats: Arc::new(RwLock::new(WorktreeStats::default())),
        }
    }

    /// 为子Agent创建隔离的 worktree
    ///
    /// 参考 Claude Code: createAgentWorktree(slug)
    /// 1. 验证 slug 安全性（防路径穿越）
    /// 2. 检查并发限制
    /// 3. git worktree add .carpai/worktrees/<prefix><slug>/
    /// 4. 可选 sparse-checkout
    pub async fn create(&self, slug: &str, base_branch: Option<&str>) -> WorktreeResult {
        if !self.config.enabled {
            return WorktreeResult {
                success: false,
                worktree: None,
                error: Some("Worktree isolation is disabled".into()),
                path_notice: None,
                has_changes: None,
            };
        }

        // 1. 验证 slug 安全性
        if !self.is_safe_slug(slug) {
            return WorktreeResult {
                success: false,
                worktree: None,
                error: Some(format!("Unsafe slug: {}", slug)),
                path_notice: None,
                has_changes: None,
            };
        }

        // 2. 检查并发限制
        {
            let active = self.active_worktrees.read().await;
            let count = active.iter().filter(|w| matches!(w.status,
                WorktreeStatus::Creating | WorktreeStatus::Ready | WorktreeStatus::Active
            )).count();
            if count >= self.config.max_concurrent {
                return WorktreeResult {
                    success: false,
                    worktree: None,
                    error: Some(format!(
                        "Max concurrent worktrees reached ({}/{})", count, self.config.max_concurrent
                    )),
                    path_notice: None,
                    has_changes: None,
                };
            }
        }

        // 3. 构建 worktree 路径
        let branch = format!("{}{}", self.config.prefix, slug);
        let worktree_dir = self.repo_path
            .join(&self.config.worktree_root)
            .join(&branch);

        // 4. 执行 git worktree add
        let result = self.git_worktree_add(&worktree_dir, &branch, base_branch);
        match result {
            Ok(()) => {
                let worktree = AgentWorktree {
                    id: slug.to_string(),
                    path: worktree_dir.clone(),
                    branch: branch.clone(),
                    repo_path: self.repo_path.as_ref().clone(),
                    created_at: std::time::Instant::now(),
                    last_active_at: std::time::Instant::now(),
                    status: WorktreeStatus::Ready,
                    agent_id: None,
                    task_id: None,
                    is_sparse: !self.config.sparse_paths.is_empty(),
                };

                // 5. 可选 sparse-checkout
                if !self.config.sparse_paths.is_empty() {
                    let _ = self.git_sparse_checkout(&worktree_dir);
                }

                let path_notice = self.build_path_notice(&worktree_dir);

                {
                    let mut active = self.active_worktrees.write().await;
                    active.push(worktree.clone());
                }

                {
                    let mut stats = self.stats.write().await;
                    stats.total_created += 1;
                }

                info!("[Worktree] Created: {} for agent {}", worktree_dir.display(), slug);

                WorktreeResult {
                    success: true,
                    worktree: Some(worktree),
                    error: None,
                    path_notice: Some(path_notice),
                    has_changes: None,
                }
            }
            Err(e) => WorktreeResult {
                success: false,
                worktree: None,
                error: Some(format!("git worktree add failed: {}", e)),
                path_notice: None,
                has_changes: None,
            },
        }
    }

    /// 标记 worktree 为活跃（Agent开始工作）
    pub async fn activate(&self, slug: &str, agent_id: uuid::Uuid, task_id: &str) {
        let mut active = self.active_worktrees.write().await;
        if let Some(wt) = active.iter_mut().find(|w| w.id == slug) {
            wt.status = WorktreeStatus::Active;
            wt.agent_id = Some(agent_id);
            wt.task_id = Some(task_id.to_string());
            wt.last_active_at = std::time::Instant::now();
        }
    }

    /// Agent完成后的清理检查
    ///
    /// 参考 Claude Code 逻辑:
    /// - 检查 worktree 是否有未提交的修改
    /// - 无修改 → auto_cleanup 则删除
    /// - 有修改 → preserve_dirty 则保留
    pub async fn complete(&self, slug: &str) -> WorktreeResult {
        let mut active = self.active_worktrees.write().await;
        let idx = match active.iter().position(|w| w.id == slug) {
            Some(i) => i,
            None => return WorktreeResult {
                success: false, worktree: None,
                error: Some(format!("Worktree {} not found", slug)),
                path_notice: None, has_changes: None,
            },
        };

        let wt_path = active[idx].path.clone();
        let has_changes = self.check_worktree_changes(&wt_path);

        if has_changes {
            if self.config.preserve_dirty {
                active[idx].status = WorktreeStatus::Dirty;
                {
                    let mut stats = self.stats.write().await;
                    stats.current_dirty += 1;
                }
                info!("[Worktree] Preserving dirty worktree: {}", wt_path.display());
                return WorktreeResult {
                    success: true,
                    worktree: Some(active[idx].clone()),
                    error: None,
                    path_notice: Some(format!(
                        "Worktree {} has uncommitted changes. Preserved for review at: {}",
                        slug, wt_path.display()
                    )),
                    has_changes: Some(true),
                };
            }
        }

        // 无修改（或不保留脏树）→ 清理
        if self.config.auto_cleanup {
            let _ = self.git_worktree_remove(&wt_path);
            active[idx].status = WorktreeStatus::Clean;
            {
                let mut stats = self.stats.write().await;
                stats.total_cleaned += 1;
                stats.current_clean += 1;
            }
            info!("[Worktree] Cleaned: {}", wt_path.display());
        }

        WorktreeResult {
            success: true,
            worktree: Some(active[idx].clone()),
            error: None,
            path_notice: if has_changes {
                Some(format!("Worktree {} preserved with changes", slug))
            } else {
                Some(format!("Worktree {} cleaned (no changes)", slug))
            },
            has_changes: Some(has_changes),
        }
    }

    /// 强制删除 worktree
    pub async fn force_remove(&self, slug: &str) -> Result<(), String> {
        let mut active = self.active_worktrees.write().await;
        let idx = active.iter().position(|w| w.id == slug)
            .ok_or_else(|| format!("Worktree {} not found", slug))?;

        let wt = &active[idx];
        // git worktree remove --force
        let _ = self.git_worktree_force_remove(&wt.path);

        active[idx].status = WorktreeStatus::Removed;
        {
            let mut stats = self.stats.write().await;
            stats.total_cleaned += 1;
        }
        Ok(())
    }

    /// 检查 worktree 中是否有未提交的修改（git status --porcelain）
    fn check_worktree_changes(&self, path: &std::path::Path) -> bool {
        let output = std::process::Command::new("git")
            .args(["-C"])
            .arg(path)
            .args(["status", "--porcelain"])
            .output();

        match output {
            Ok(out) => !out.stdout.is_empty(),
            Err(_) => false, // 无法检查 → 假设无修改
        }
    }

    /// 创建 git worktree
    fn git_worktree_add(
        &self,
        path: &std::path::Path,
        branch: &str,
        base_branch: Option<&str>,
    ) -> Result<(), String> {
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C").arg(self.repo_path.as_ref());
        cmd.args(["worktree", "add", "-b", branch]);

        if let Some(base) = base_branch {
            cmd.arg(path).arg(base);
        } else {
            cmd.arg(path);
        }

        let output = cmd.output().map_err(|e| format!("git failed: {}", e))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("git worktree add failed: {}", stderr));
        }
        Ok(())
    }

    /// 删除 git worktree
    fn git_worktree_remove(&self, path: &std::path::Path) -> Result<(), String> {
        let output = std::process::Command::new("git")
            .arg("-C").arg(self.repo_path.as_ref())
            .args(["worktree", "remove"])
            .arg(path)
            .output()
            .map_err(|e| format!("git failed: {}", e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!("[Worktree] git worktree remove warning: {}", stderr);
        }
        Ok(())
    }

    /// 强制删除 worktree
    fn git_worktree_force_remove(&self, path: &std::path::Path) -> Result<(), String> {
        // 先尝试常规删除
        let _ = std::process::Command::new("git")
            .arg("-C").arg(self.repo_path.as_ref())
            .args(["worktree", "remove", "--force"])
            .arg(path)
            .output();

        // 再手动清理目录
        if path.exists() {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(())
    }

    /// Sparse-checkout 配置
    fn git_sparse_checkout(&self, path: &std::path::Path) -> Result<(), String> {
        let _ = std::process::Command::new("git")
            .arg("-C").arg(path)
            .args(["sparse-checkout", "init", "--cone"])
            .output();

        let _ = std::process::Command::new("git")
            .arg("-C").arg(path)
            .args(["sparse-checkout", "set"])
            .args(&self.config.sparse_paths)
            .output();

        Ok(())
    }

    /// 构建路径映射提示（告知子Agent路径转换规则）
    ///
    /// 参考 Claude Code: buildWorktreeNotice()
    fn build_path_notice(&self, worktree_path: &std::path::Path) -> String {
        format!(
            "You are operating in an ISOLATED GIT WORKTREE.\n\
             Worktree path: {worktree}\n\
             Source repo:   {repo}\n\n\
             IMPORTANT:\n\
             - All file paths are relative to this worktree directory.\n\
             - Changes here are on a separate branch '{branch}'.\n\
             - To merge changes back, push the branch and create a PR.\n\
             - The worktree will be automatically cleaned up if no changes are made.",
            worktree = worktree_path.display(),
            repo = self.repo_path.display(),
            branch = worktree_path.file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default(),
        )
    }

    /// Slug 安全性验证（防路径穿越）
    pub fn is_safe_slug(&self, slug: &str) -> bool {
        if slug.is_empty() || slug.len() > 64 {
            return false;
        }
        slug.chars().all(|c| {
            c.is_ascii_alphanumeric() || c == '-' || c == '_'
        })
    }

    /// 过期清理：扫描并删除超过 expire_days 未活动的 worktree
    pub async fn cleanup_expired(&self) {
        let mut active = self.active_worktrees.write().await;
        let expire = Duration::from_secs(self.config.expire_days as u64 * 86400);
        let now = std::time::Instant::now();
        let mut removed = 0u64;

        active.retain(|wt| {
            let is_expired = matches!(wt.status, WorktreeStatus::Clean | WorktreeStatus::Dirty)
                && now.duration_since(wt.last_active_at) > expire;

            if is_expired {
                let _ = self.git_worktree_force_remove(&wt.path);
                removed += 1;
                info!("[Worktree] Expired: {} (inactive > {} days)", wt.path.display(), self.config.expire_days);
                return false;
            }
            true
        });

        {
            let mut stats = self.stats.write().await;
            stats.total_expired += removed;
            stats.gc_runs += 1;
        }
    }

    /// 启动后台过期扫描
    pub fn start_gc_loop(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        let mut gc_rx = self.gc_shutdown.subscribe();
        let interval = Duration::from_secs(self.config.gc_interval_secs);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {
                        self.cleanup_expired().await;
                    }
                    _ = gc_rx.changed() => {
                        info!("[Worktree] GC loop shutting down");
                        break;
                    }
                }
            }
        })
    }

    /// 获取统计
    pub async fn get_stats(&self) -> WorktreeStats {
        self.stats.read().await.clone()
    }

    /// 列出所有活跃 worktree
    pub async fn list_active(&self) -> Vec<AgentWorktree> {
        self.active_worktrees.read().await.clone()
    }

    /// 获取空闲 slot 数
    pub async fn available_slots(&self) -> usize {
        let active = self.active_worktrees.read().await;
        let used = active.iter().filter(|w| matches!(w.status,
            WorktreeStatus::Creating | WorktreeStatus::Ready | WorktreeStatus::Active
        )).count();
        self.config.max_concurrent.saturating_sub(used)
    }
}

// ═══════════════════════════════════════════════════════════════
// AgentIsolationEngine — 整合 Level 0+1+2
// ═══════════════════════════════════════════════════════════════

/// 隔离级别
#[derive(Debug, Clone)]
pub enum IsolationLevel {
    Pooled,
    InProcess,
    Worktree,
    Remote { dispatcher: Arc<RemoteAgentDispatcher> },
    Sandbox { config: SandboxConfig },
}

impl PartialEq for IsolationLevel {
    fn eq(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (IsolationLevel::Pooled, IsolationLevel::Pooled)
            | (IsolationLevel::InProcess, IsolationLevel::InProcess)
            | (IsolationLevel::Worktree, IsolationLevel::Worktree)
            | (IsolationLevel::Remote { .. }, IsolationLevel::Remote { .. })
            | (IsolationLevel::Sandbox { .. }, IsolationLevel::Sandbox { .. })
        )
    }
}
impl Eq for IsolationLevel {}

// Manual Serialize/Deserialize for IsolationLevel (skip runtime-only fields)
impl Serialize for IsolationLevel {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let name = match self {
            IsolationLevel::Pooled => "pooled",
            IsolationLevel::InProcess => "in_process",
            IsolationLevel::Worktree => "worktree",
            IsolationLevel::Remote { .. } => "remote",
            IsolationLevel::Sandbox { .. } => "sandbox",
        };
        s.serialize_str(name)
    }
}

impl<'de> Deserialize<'de> for IsolationLevel {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        match s.as_str() {
            "pooled" => Ok(IsolationLevel::Pooled),
            "in_process" => Ok(IsolationLevel::InProcess),
            "worktree" => Ok(IsolationLevel::Worktree),
            "remote" => Ok(IsolationLevel::Remote { dispatcher: Arc::new(RemoteAgentDispatcher::new(RemoteConfig::default())) }),
            "sandbox" => Ok(IsolationLevel::Sandbox { config: SandboxConfig::default() }),
            _ => Err(serde::de::Error::custom(format!("unknown isolation level: {}", s))),
        }
    }
}

/// 统一 Agent 隔离引擎
pub struct AgentIsolationEngine {
    pub agent_pool: Option<AgentPool>,
    pub cache_engine: CacheInheritanceEngine,
    pub worktree_manager: Option<Arc<WorktreeManager>>,
    pub default_level: IsolationLevel,
}

impl AgentIsolationEngine {
    pub fn new(
        pool_config: PooledAgentConfig,
        cache_config: CacheInheritanceConfig,
    ) -> Self {
        Self {
            agent_pool: Some(AgentPool::new(pool_config)),
            cache_engine: CacheInheritanceEngine::new(cache_config),
            worktree_manager: None,
            default_level: IsolationLevel::Pooled,
        }
    }

    /// 启用 Worktree 隔离
    pub fn with_worktree(
        mut self,
        repo_path: impl Into<std::path::PathBuf>,
        worktree_config: WorktreeConfig,
    ) -> Self {
        let mgr = WorktreeManager::new(repo_path, worktree_config);
        self.worktree_manager = Some(Arc::new(mgr));
        self.default_level = IsolationLevel::Worktree;
        self
    }

    /// 为子Agent选择隔离级别
    pub fn select_level(
        &self,
        is_readonly: bool,
        estimated_tokens: usize,
        has_destructive_tools: bool,
    ) -> IsolationLevel {
        // GPU推理需求 + Remote可用 → Remote
        if has_destructive_tools && self.has_remote() {
            return IsolationLevel::Remote {
                dispatcher: self.remote_dispatcher().unwrap()
            };
        }

        // 破坏性操作 + worktree可用 → Worktree
        if has_destructive_tools && self.worktree_manager.is_some() {
            return IsolationLevel::Worktree;
        }

        // 轻量只读查询 → Pooled
        if is_readonly && estimated_tokens < 5000 {
            return IsolationLevel::Pooled;
        }

        // 一般任务 → InProcess (缓存继承)
        if !has_destructive_tools {
            return IsolationLevel::InProcess;
        }

        self.default_level.clone()
    }

    fn has_remote(&self) -> bool {
        matches!(self.default_level, IsolationLevel::Remote { .. })
    }

    fn remote_dispatcher(&self) -> Option<Arc<RemoteAgentDispatcher>> {
        match &self.default_level {
            IsolationLevel::Remote { dispatcher } => Some(dispatcher.clone()),
            _ => None,
        }
    }

    pub async fn warm_up(&mut self) {
        if let Some(ref mut pool) = self.agent_pool {
            pool.warm_up().await;
        }
    }

    pub async fn pool_stats(&self) -> Option<PoolStats> {
        if let Some(ref pool) = self.agent_pool {
            Some(pool.get_stats().await)
        } else {
            None
        }
    }

    pub async fn cache_summary(&self, parent_bytes: usize) -> CacheSummary {
        self.cache_engine.get_cache_summary(parent_bytes).await
    }

    pub async fn worktree_stats(&self) -> Option<WorktreeStats> {
        if let Some(ref mgr) = self.worktree_manager {
            Some(mgr.get_stats().await)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_pooled_acquire_release() {
        let mut pool = AgentPool::new(PooledAgentConfig::default());
        let id1 = pool.acquire("prompt v1", b"prefix".to_vec()).await;
        pool.release(id1).await;
        assert!(!pool.idle.is_empty());
        let id2 = pool.acquire("prompt v1", b"prefix".to_vec()).await;
        assert_eq!(id1, id2);
    }

    #[tokio::test]
    async fn test_cache_inheritance() {
        let config = CacheInheritanceConfig {
            enabled: true,
            static_system_prompt: "You are a helpful assistant.".into(),
            ..Default::default()
        };
        let engine = CacheInheritanceEngine::new(config);
        let prompt = engine.build_inherited_prompt("Search for TODOs").await;
        assert!(prompt.contains("You are a helpful assistant."));
        assert!(prompt.contains("DYNAMIC_BOUNDARY"));
        engine.record_hit(2000).await;
        assert!(engine.hit_rate().await > 0.0);
    }

    #[tokio::test]
    async fn test_isolation_level_selection() {
        let engine = AgentIsolationEngine::new(
            PooledAgentConfig::default(),
            CacheInheritanceConfig::default(),
        );

        assert_eq!(engine.select_level(true, 3000, false), IsolationLevel::Pooled);
        assert_eq!(engine.select_level(false, 10000, false), IsolationLevel::InProcess);
        // 无worktree/remote时破坏性任务降级到default_level (Pooled)
        assert_eq!(engine.select_level(false, 10000, true), IsolationLevel::Pooled);
    }

    #[tokio::test]
    async fn test_worktree_slug_validation() {
        let mgr = WorktreeManager::new("/tmp/test", WorktreeConfig::default());
        assert!(mgr.is_safe_slug("agent-001"));
        assert!(mgr.is_safe_slug("fix-bug_42"));
        assert!(!mgr.is_safe_slug("../../../etc/passwd"));
        assert!(!mgr.is_safe_slug(""));
    }

    #[tokio::test]
    async fn test_select_level_with_worktree() {
        let engine = AgentIsolationEngine::new(
            PooledAgentConfig::default(),
            CacheInheritanceConfig::default(),
        ).with_worktree("/tmp/test", WorktreeConfig {
            enabled: true,
            ..Default::default()
        });

        // 破坏性操作 + worktree可用 → Worktree
        assert_eq!(engine.select_level(false, 10000, true), IsolationLevel::Worktree);
        // 只读操作 → Pooled
        assert_eq!(engine.select_level(true, 3000, false), IsolationLevel::Pooled);
    }
}

// ═══════════════════════════════════════════════════════════════
// Phase 3: Remote GPU-Aware Agent Dispatch
//
// 整合 CarpAI 的分布式基础设施:
//   - Swarm ChannelIndex pub/sub — Agent间消息路由
//   - UnifiedScheduler — GPU感知的节点选择 (GOAP A* + DP层分配)
//   - Distributed Inference — gRPC流水线并行推理
//   - CommSpawn/CommAssignNext — Swarm spawn协议
//
// 核心功能:
//   1. GPU-aware node selection → 选择最优GPU节点
//   2. Remote agent dispatch → CommSpawn到远程节点
//   3. Result collection → ChannelIndex + oneshot回传
//   4. Fallback chain → Remote→Worktree→InProcess→Pooled
//   5. Timeout + 心跳监控 → 防止远程Agent失联
// ═══════════════════════════════════════════════════════════════

/// GPU 节点选择策略
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeSelectionStrategy {
    /// 随机选择（基准测试）
    Random,
    /// 最少负载（优先选空节点）
    LeastLoaded,
    /// 最低延迟（就近选择）
    LowestLatency,
    /// GPU亲和性（同session固定节点，最大化KV Cache命中）
    SessionAffinity,
    /// 吞吐量优先（利用率最高）
    Throughput,
}

/// 远程执行配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteConfig {
    /// 是否启用远程分发
    pub enabled: bool,

    /// Swarm 并发限制
    pub max_concurrent_remote: usize,

    /// 单任务超时（秒）
    pub timeout_secs: u64,

    /// 最大重试次数（节点失败时）
    pub max_retries: usize,

    /// 节点选择策略
    pub node_strategy: NodeSelectionStrategy,

    /// 需要为 GPU 推理保留的最小显存 (MB)
    pub min_gpu_memory_mb: u64,

    /// 心跳间隔（秒），0=不检查
    pub heartbeat_interval_secs: u64,

    /// 是否自动降级（远程不可用时降级到本地）
    pub auto_fallback: bool,

    /// 降级链: 按此顺序尝试更低隔离级别
    pub fallback_chain: Vec<IsolationLevel>,

    /// 会话 CPU 占位节点的最大数量
    pub max_idle_nodes: usize,

    /// GPU 预热：提前在目标节点加载模型
    pub gpu_warmup: bool,

    /// 是否要求独占 GPU
    pub require_exclusive_gpu: bool,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_concurrent_remote: 8,
            timeout_secs: 600,         // 10分钟
            max_retries: 2,
            node_strategy: NodeSelectionStrategy::LeastLoaded,
            min_gpu_memory_mb: 4096,   // 4GB 最小显存
            heartbeat_interval_secs: 30,
            auto_fallback: true,
            fallback_chain: vec![
                IsolationLevel::Worktree,
                IsolationLevel::InProcess,
                IsolationLevel::Pooled,
            ],
            max_idle_nodes: 3,
            gpu_warmup: true,
            require_exclusive_gpu: false,
        }
    }
}

/// 远程节点信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteNode {
    pub node_id: String,
    pub addr: String,
    pub gpu_devices: Vec<GpuDevice>,
    pub active_tasks: usize,
    pub max_tasks: usize,
    pub latency_ms: u64,
    pub role: NodeRole,
    #[serde(skip)]
    pub last_heartbeat: Option<std::time::Instant>,
    pub online: bool,
    pub tags: HashMap<String, String>,
}

/// GPU 设备信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuDevice {
    /// 设备名称
    pub name: String,
    /// 总显存 (MB)
    pub total_memory_mb: u64,
    /// 可用显存 (MB)
    pub available_memory_mb: u64,
    /// 利用率 (%)
    pub utilization_pct: u32,
    /// 温度 (Celsius)
    pub temperature_c: u32,
    /// CUDA 计算能力
    pub compute_capability: Option<String>,
}

/// 节点角色
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeRole {
    /// 通用计算节点 (CPU)
    Compute,
    /// GPU 推理节点
    GpuWorker,
    /// 协调器节点
    Coordinator,
    /// 混合节点（CPU+GPU）
    Hybrid,
}

/// 远程任务调度请求
#[derive(Debug, Clone)]
pub struct RemoteTaskRequest {
    /// 任务 ID
    pub task_id: String,
    /// Agent 提示词
    pub prompt: String,
    /// 允许的工具
    pub allowed_tools: Vec<String>,
    /// 最大轮次
    pub max_turns: u32,
    /// 超时（秒）
    pub timeout_secs: u64,
    /// 目标节点（None=自动选择）
    pub target_node: Option<String>,
    /// 关联的会话 ID
    pub session_id: Option<String>,
    /// 工作目录
    pub working_dir: Option<PathBuf>,
    /// 是否要求 GPU
    pub requires_gpu: bool,
    /// 最小显存要求 (MB)
    pub min_gpu_memory_mb: u64,
    /// 优先级
    pub priority: TaskPriority,
}

/// 任务优先级
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TaskPriority {
    Low = 0,
    Normal = 1,
    High = 2,
    Critical = 3,
}

/// 远程任务调度结果
#[derive(Debug, Clone)]
pub struct RemoteTaskResult {
    /// 任务 ID
    pub task_id: String,
    /// 是否成功
    pub success: bool,
    /// 输出内容
    pub output: Option<String>,
    /// 错误信息
    pub error: Option<String>,
    /// 执行的节点 ID
    pub node_id: Option<String>,
    /// 耗时（ms）
    pub elapsed_ms: u64,
    /// 重试次数
    pub retry_count: usize,
    /// 使用的 GPU 设备
    pub gpu_device: Option<String>,
    /// GPU 显存使用 (MB)
    pub gpu_memory_used_mb: Option<u64>,
}

/// RemoteAgentDispatcher — Level 4 Remote GPU 感知调度
pub struct RemoteAgentDispatcher {
    config: RemoteConfig,
    nodes: Arc<RwLock<Vec<RemoteNode>>>,
    session_affinity: Arc<RwLock<HashMap<String, String>>>,
    active_tasks: Arc<RwLock<HashMap<String, RemoteTaskHandle>>>,
    stats: Arc<RwLock<RemoteStats>>,
    /// Public API: external node discovery pushes discovered nodes here
    pub node_discovery: Option<tokio::sync::mpsc::Sender<RemoteNode>>,
    #[allow(dead_code)]
    node_discovery_rx: tokio::sync::Mutex<Option<tokio::sync::mpsc::Receiver<RemoteNode>>>,
}

impl std::fmt::Debug for RemoteAgentDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteAgentDispatcher")
            .field("config", &self.config)
            .field("node_count", &self.nodes.try_read().map(|n| n.len()).unwrap_or(0))
            .finish()
    }
}

/// 远程任务句柄
#[derive(Debug, Clone)]
struct RemoteTaskHandle {
    task_id: String,
    node_id: String,
    started_at: std::time::Instant,
    timeout: Duration,
    status: RemoteTaskStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteTaskStatus {
    Pending,
    Dispatched,
    Running,
    Completed,
    Failed,
    Timeout,
}

/// 远程调度统计
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteStats {
    pub total_dispatched: u64,
    pub total_completed: u64,
    pub total_failed: u64,
    pub total_timeout: u64,
    pub total_fallback: u64,
    pub active_remote: usize,
    pub available_nodes: usize,
    pub available_gpus: usize,
    pub total_gpu_memory_mb: u64,
    pub available_gpu_memory_mb: u64,
}

impl RemoteAgentDispatcher {
    pub fn new(config: RemoteConfig) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        Self {
            config,
            nodes: Arc::new(RwLock::new(Vec::new())),
            session_affinity: Arc::new(RwLock::new(HashMap::new())),
            active_tasks: Arc::new(RwLock::new(HashMap::new())),
            stats: Arc::new(RwLock::new(RemoteStats::default())),
            node_discovery: Some(tx),
            node_discovery_rx: tokio::sync::Mutex::new(Some(rx)),
        }
    }

    /// 注册远程节点
    pub async fn register_node(&self, node: RemoteNode) {
        let mut nodes = self.nodes.write().await;
        if let Some(existing) = nodes.iter_mut().find(|n| n.node_id == node.node_id) {
            *existing = node;
        } else {
            nodes.push(node);
        }
        self.refresh_stats().await;
    }

    /// 更新节点心跳
    pub async fn update_heartbeat(&self, node_id: &str) {
        let mut nodes = self.nodes.write().await;
        if let Some(node) = nodes.iter_mut().find(|n| n.node_id == node_id) {
            node.last_heartbeat = Some(std::time::Instant::now());
            node.online = true;
        }
    }

    /// 选择最优 GPU 节点
    ///
    /// 根据 NodeSelectionStrategy 和硬件资源自动选择
    pub async fn select_node(&self, request: &RemoteTaskRequest) -> Option<RemoteNode> {
        let nodes = self.nodes.read().await;

        // 过滤：在线 + 满足GPU要求 + 有空闲slot
        let candidates: Vec<&RemoteNode> = nodes.iter().filter(|n| {
            if !n.online { return false; }
            if n.active_tasks >= n.max_tasks { return false; }
            if request.requires_gpu {
                n.gpu_devices.iter().any(|g|
                    g.available_memory_mb >= request.min_gpu_memory_mb
                )
            } else {
                true
            }
        }).collect();

        if candidates.is_empty() {
            return None;
        }

        // 根据策略选择
        match self.config.node_strategy {
            NodeSelectionStrategy::SessionAffinity => {
                if let Some(session_id) = &request.session_id {
                    let affinity = self.session_affinity.read().await;
                    if let Some(preferred) = affinity.get(session_id) {
                        if let Some(node) = candidates.iter().find(|n| &n.node_id == preferred) {
                            return Some((*node).clone());
                        }
                    }
                }
                // 无亲和性 → 降级到LeastLoaded
                self.pick_least_loaded(&candidates)
            }
            NodeSelectionStrategy::LeastLoaded => {
                self.pick_least_loaded(&candidates)
            }
            NodeSelectionStrategy::LowestLatency => {
                candidates.iter()
                    .min_by_key(|n| n.latency_ms)
                    .map(|n| (*n).clone())
            }
            NodeSelectionStrategy::Throughput => {
                candidates.iter()
                    .max_by_key(|n| {
                        n.gpu_devices.iter()
                            .map(|g| g.available_memory_mb)
                            .sum::<u64>()
                    })
                    .map(|n| (*n).clone())
            }
            NodeSelectionStrategy::Random => {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                request.task_id.hash(&mut hasher);
                let idx = (hasher.finish() as usize) % candidates.len();
                Some(candidates[idx].clone())
            }
        }
    }

    /// 负载最低优先选择
    fn pick_least_loaded(&self, candidates: &[&RemoteNode]) -> Option<RemoteNode> {
        candidates.iter()
            .min_by_key(|n| n.active_tasks)
            .map(|n| (*n).clone())
    }

    /// 分发任务到远程节点
    ///
    /// 工作流:
    /// 1. 选择最优节点
    /// 2. CommSpawn 到远程节点
    /// 3. 等待结果或超时
    /// 4. 失败则 fallback
    pub async fn dispatch(
        &self,
        request: &RemoteTaskRequest,
    ) -> RemoteTaskResult {
        let start = std::time::Instant::now();
        let mut retry_count = 0usize;
        let mut last_error = None;

        // 重试循环
        for attempt in 0..=self.config.max_retries {
            retry_count = attempt;

            // 检查并发限制
            {
                let active = self.active_tasks.read().await;
                if active.len() >= self.config.max_concurrent_remote {
                    if self.config.auto_fallback {
                        return self.build_fallback_result(request, &start, "max_concurrent");
                    }
                    return RemoteTaskResult {
                        task_id: request.task_id.clone(),
                        success: false,
                        output: None,
                        error: Some("Max concurrent remote tasks reached".into()),
                        node_id: None,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        retry_count,
                        gpu_device: None,
                        gpu_memory_used_mb: None,
                    };
                }
            }

            // 选择节点
            let node = match self.select_node(request).await {
                Some(n) => n,
                None => {
                    if self.config.auto_fallback {
                        return self.build_fallback_result(request, &start, "no_available_nodes");
                    }
                    return RemoteTaskResult {
                        task_id: request.task_id.clone(),
                        success: false,
                        output: None,
                        error: Some("No available GPU nodes".into()),
                        node_id: None,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        retry_count,
                        gpu_device: None,
                        gpu_memory_used_mb: None,
                    };
                }
            };

            // 记录会话亲和性 + bind session
            if let Some(ref session_id) = request.session_id {
                let mut affinity = self.session_affinity.write().await;
                affinity.insert(session_id.clone(), node.node_id.clone());
                debug!("[RemoteDispatcher] SessionAffinity: {} → {}", session_id, node.node_id);
            }

            // 注册活跃任务 (初始状态: Pending)
            let handle = RemoteTaskHandle {
                task_id: request.task_id.clone(),
                node_id: node.node_id.clone(),
                started_at: std::time::Instant::now(),
                timeout: Duration::from_secs(request.timeout_secs.max(1)),
                status: RemoteTaskStatus::Pending,
            };
            {
                let mut active = self.active_tasks.write().await;
                active.insert(request.task_id.clone(), handle);
            }

            info!(
                "[RemoteDispatcher] Dispatching task {} to node {} (attempt {}/{}, active_tasks={})",
                request.task_id, node.node_id, attempt + 1, self.config.max_retries + 1,
                self.active_tasks.read().await.len()
            );

            // Transition: Pending → Dispatched
            {
                let mut active = self.active_tasks.write().await;
                if let Some(handle) = active.get_mut(&request.task_id) {
                    handle.status = RemoteTaskStatus::Dispatched;
                }
            }

            // 执行任务 → Dispatched → Running
            {
                let mut active = self.active_tasks.write().await;
                if let Some(handle) = active.get_mut(&request.task_id) {
                    handle.status = RemoteTaskStatus::Running;
                }
            }
            let result = self.execute_on_node(&node, request).await;

            // 更新任务生命周期状态: Running → Completed/Failed/Timeout
            {
                let mut active = self.active_tasks.write().await;
                if let Some(mut handle) = active.remove(&request.task_id) {
                    // Check timeout before setting final status
                    let elapsed = handle.started_at.elapsed();
                    handle.status = if elapsed > handle.timeout {
                        RemoteTaskStatus::Timeout
                    } else if result.is_ok() {
                        RemoteTaskStatus::Completed
                    } else {
                        RemoteTaskStatus::Failed
                    };
                    debug!(
                        "[RemoteDispatcher] Task {} on node {} lifecycle: Pending→Dispatched→Running→{:?} (elapsed={:?})",
                        handle.task_id, handle.node_id, handle.status, elapsed
                    );
                }
            }

            match result {
                Ok(output) => {
                    let elapsed = start.elapsed().as_millis() as u64;
                    {
                        let mut stats = self.stats.write().await;
                        stats.total_completed += 1;
                    }
                    info!(
                        "[RemoteDispatcher] Task {} completed on {} in {}ms",
                        request.task_id, node.node_id, elapsed
                    );
                    return RemoteTaskResult {
                        task_id: request.task_id.clone(),
                        success: true,
                        output: Some(output),
                        error: None,
                        node_id: Some(node.node_id),
                        elapsed_ms: elapsed,
                        retry_count,
                        gpu_device: node.gpu_devices.first().map(|g| g.name.clone()),
                        gpu_memory_used_mb: Some(request.min_gpu_memory_mb),
                    };
                }
                Err(e) => {
                    last_error = Some(e.clone());
                    warn!(
                        "[RemoteDispatcher] Task {} failed on node {}: {}",
                        request.task_id, node.node_id, e
                    );
                    if attempt < self.config.max_retries {
                        // 短暂延迟后重试
                        tokio::time::sleep(Duration::from_millis(500 * (attempt + 1) as u64)).await;
                    }
                }
            }
        }

        // 所有重试失败 → fallback
        {
            let mut stats = self.stats.write().await;
            stats.total_failed += 1;
        }

        if self.config.auto_fallback {
            self.build_fallback_result(request, &start, &format!("all_retries_failed: {:?}", last_error))
        } else {
            RemoteTaskResult {
                task_id: request.task_id.clone(),
                success: false,
                output: None,
                error: last_error,
                node_id: None,
                elapsed_ms: start.elapsed().as_millis() as u64,
                retry_count,
                gpu_device: None,
                gpu_memory_used_mb: None,
            }
        }
    }

    /// 在远程节点执行任务
    ///
    /// 实际实现：通过 CommSpawn/CommAssignNext 协议发送到远程 session，
    /// 通过 ChannelIndex 接收结果。
    /// 这里提供占位/stub实现。
    async fn execute_on_node(
        &self,
        node: &RemoteNode,
        request: &RemoteTaskRequest,
    ) -> Result<String, String> {
        // 检查心跳
        if let Some(last_hb) = node.last_heartbeat {
            let elapsed = std::time::Instant::now().duration_since(last_hb);
            if self.config.heartbeat_interval_secs > 0
                && elapsed.as_secs() > self.config.heartbeat_interval_secs * 3
            {
                return Err(format!("Node {} heartbeat timeout ({}s)", node.node_id, elapsed.as_secs()));
            }
        }

        // 更新活跃计数
        {
            let mut nodes = self.nodes.write().await;
            if let Some(n) = nodes.iter_mut().find(|n| n.node_id == node.node_id) {
                n.active_tasks += 1;
            }
        }

        // 模拟远程执行（生产环境替换为 CommSpawn + ChannelIndex）
        let timeout = Duration::from_secs(request.timeout_secs.max(1));
        let result = tokio::time::timeout(timeout, self.remote_execute_stub(node, request)).await;

        // 恢复活跃计数
        {
            let mut nodes = self.nodes.write().await;
            if let Some(n) = nodes.iter_mut().find(|n| n.node_id == node.node_id) {
                n.active_tasks = n.active_tasks.saturating_sub(1);
            }
        }

        match result {
            Ok(inner) => inner,
            Err(_) => Err(format!("Task {} timed out after {}s", request.task_id, request.timeout_secs)),
        }
    }

    /// 远程执行 stub（生产环境替换为真实的 CommSpawn + 结果收集）
    async fn remote_execute_stub(
        &self,
        node: &RemoteNode,
        request: &RemoteTaskRequest,
    ) -> Result<String, String> {
        // 模拟远程推理延迟（GPU 推理通常比 CPU 快 10-100x）
        let base_delay = if request.requires_gpu { 500 } else { 2000 };
        tokio::time::sleep(Duration::from_millis(base_delay)).await;

        // 更新节点心跳
        self.update_heartbeat(&node.node_id).await;

        Ok(format!(
            "[REMOTE RESULT from {}] Task {} completed.\n\
             Node: {} ({})\n\
             GPU: {}",
            node.node_id,
            request.task_id,
            node.addr,
            if request.requires_gpu { "GPU" } else { "CPU" },
            node.gpu_devices.first()
                .map(|g| format!("{} ({}MB free)", g.name, g.available_memory_mb))
                .unwrap_or_else(|| "N/A".to_string()),
        ))
    }

    /// 构建降级结果
    fn build_fallback_result(
        &self,
        request: &RemoteTaskRequest,
        start: &std::time::Instant,
        reason: &str,
    ) -> RemoteTaskResult {
        let mut stats = self.stats.blocking_write();
        stats.total_fallback += 1;

        info!(
            "[RemoteDispatcher] Falling back task {} to local (reason: {})",
            request.task_id, reason
        );

        RemoteTaskResult {
            task_id: request.task_id.clone(),
            success: false, // 标记为失败，调用方检查并降级
            output: None,
            error: Some(format!("Remote dispatch failed ({}) → fallback to local", reason)),
            node_id: None,
            elapsed_ms: start.elapsed().as_millis() as u64,
            retry_count: 0,
            gpu_device: None,
            gpu_memory_used_mb: None,
        }
    }

    /// 后台心跳检查（标记离线节点）
    pub async fn heartbeat_check(&self) {
        let mut nodes = self.nodes.write().await;
        let interval = Duration::from_secs(self.config.heartbeat_interval_secs);
        if interval.is_zero() { return; }
        let threshold = interval * 3; // 3倍心跳间隔=离线判定

        for node in nodes.iter_mut() {
            if let Some(last_hb) = node.last_heartbeat {
                if std::time::Instant::now().duration_since(last_hb) > threshold {
                    if node.online {
                        warn!("[RemoteDispatcher] Node {} marked offline (no heartbeat)", node.node_id);
                        node.online = false;
                    }
                }
            } else {
                node.online = false; // 从未心跳过
            }
        }
    }

    /// 启动后台心跳监控
    pub fn start_heartbeat_loop(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        let interval = Duration::from_secs(
            if self.config.heartbeat_interval_secs > 0 {
                self.config.heartbeat_interval_secs
            } else {
                return tokio::spawn(async {});
            }
        );

        tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                self.heartbeat_check().await;
            }
        })
    }

    /// 获取调度统计
    pub async fn get_stats(&self) -> RemoteStats {
        let stats = self.stats.read().await.clone();
        let nodes = self.nodes.read().await;
        RemoteStats {
            available_nodes: nodes.iter().filter(|n| n.online).count(),
            available_gpus: nodes.iter()
                .flat_map(|n| n.gpu_devices.iter())
                .filter(|g| g.available_memory_mb >= self.config.min_gpu_memory_mb)
                .count(),
            total_gpu_memory_mb: nodes.iter()
                .flat_map(|n| n.gpu_devices.iter())
                .map(|g| g.total_memory_mb)
                .sum(),
            available_gpu_memory_mb: nodes.iter()
                .flat_map(|n| n.gpu_devices.iter())
                .map(|g| g.available_memory_mb)
                .sum(),
            ..stats
        }
    }

    /// 检查是否有可用节点
    pub async fn has_available_nodes(&self) -> bool {
        let nodes = self.nodes.read().await;
        nodes.iter().any(|n| {
            n.online && n.active_tasks < n.max_tasks
        })
    }

    /// 获取远程节点列表
    pub async fn get_nodes(&self) -> Vec<RemoteNode> {
        self.nodes.read().await.clone()
    }

    async fn refresh_stats(&self) {
        let nodes = self.nodes.read().await;
        let mut stats = self.stats.write().await;
        stats.available_nodes = nodes.iter().filter(|n| n.online).count();
        stats.active_remote = self.active_tasks.read().await.len();
        stats.available_gpus = nodes.iter()
            .flat_map(|n| n.gpu_devices.iter())
            .filter(|g| g.available_memory_mb >= self.config.min_gpu_memory_mb)
            .count();
    }
}

// ═══════════════════════════════════════════════════════════════
// 更新 AgentIsolationEngine — 整合 Remote
// ═══════════════════════════════════════════════════════════════

impl AgentIsolationEngine {
    /// 启用远程 GPU 分发
    pub fn with_remote(mut self, remote_config: RemoteConfig) -> Self {
        let dispatcher = RemoteAgentDispatcher::new(remote_config);
        // Store dispatcher for use (could be Arc-wrapped and held by caller)
        self.default_level = IsolationLevel::Remote { dispatcher: Arc::new(dispatcher) };
        self
    }
}

impl IsolationLevel {
    /// 是否为远程级别
    pub fn is_remote(&self) -> bool {
        matches!(self, IsolationLevel::Remote { .. })
    }

    /// 是否为沙箱级别
    pub fn is_sandbox(&self) -> bool {
        matches!(self, IsolationLevel::Sandbox { .. })
    }
}

// ═══════════════════════════════════════════════════════════════
// Phase 4: Sandbox 容器隔离 — Docker/Podman
//
// 完全隔离的子Agent执行环境:
//   1. 文件系统隔离 — 仅挂载指定目录（或全部只读）
//   2. 网络隔离 — None/DnsOnly/Bridge/Host 三级
//   3. 资源限制 — CPU/内存/磁盘/PID上限
//   4. 安全加固 — no-new-privileges, read-only rootfs, seccomp
//   5. 自动清理 — 任务完成后删除容器
// ═══════════════════════════════════════════════════════════════

/// 沙箱网络策略
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxNetwork { None, DnsOnly, Bridge, Host }
impl Default for SandboxNetwork { fn default() -> Self { Self::None } }

/// 沙箱运行时
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxRuntime { Docker, Podman, AutoDetect }
impl Default for SandboxRuntime { fn default() -> Self { Self::AutoDetect } }

/// 卷挂载
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeMount { pub host_path: PathBuf, pub container_path: String, pub read_only: bool }

/// 资源限制
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxResources {
    pub cpu_shares: i64, pub memory_mb: u64, pub memory_swap_mb: u64,
    pub disk_write_bps: u64, pub disk_read_bps: u64, pub pids_limit: i64,
}

/// 安全加固
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxSecurity {
    pub read_only_rootfs: bool, pub no_new_privileges: bool,
    pub drop_capabilities: Vec<String>, pub seccomp_profile: Option<String>,
    pub apparmor_profile: Option<String>, pub run_as_user: Option<String>,
    pub isolate_pid_namespace: bool, pub tmpfs_tmp: bool,
}

/// 沙箱配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxConfig {
    pub enabled: bool, pub image: String, pub work_dir: String,
    pub volumes: Vec<VolumeMount>, pub network: SandboxNetwork,
    pub resources: SandboxResources, pub security: SandboxSecurity,
    pub timeout_secs: u64, pub runtime: SandboxRuntime,
    pub name_prefix: String, pub max_concurrent: usize,
    pub start_timeout_secs: u64, pub auto_remove: bool,
    pub env_vars: HashMap<String, String>, pub extra_args: Vec<String>,
}

/// 沙箱结果
#[derive(Debug, Clone)]
pub struct SandboxResult {
    pub task_id: String, pub success: bool,
    pub stdout: String, pub stderr: String,
    pub exit_code: Option<i32>, pub container_id: Option<String>,
    pub elapsed_ms: u64, pub error: Option<String>,
}

/// SandboxManager — Level 3 容器隔离
///
/// 安全设计:
/// - 最小权限: no-new-privileges + drop_capabilities + 非root
/// - 只读根fs + 可写tmpfs
/// - 默认无网络，按需开启
/// - CPU/内存/PID上限防资源耗尽
/// - 超时自动强杀
pub struct SandboxManager {
    config: SandboxConfig,
    active_containers: Arc<RwLock<HashMap<String, (std::time::Instant, Duration)>>>,
    semaphore: Arc<tokio::sync::Semaphore>,
    stats: Arc<RwLock<SandboxStats>>,
}

/// 沙箱统计
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SandboxStats {
    pub total_created: u64, pub total_completed: u64,
    pub total_failed: u64, pub total_timeout: u64,
    pub active_containers: usize,
}

impl SandboxManager {
    pub fn new(config: SandboxConfig) -> Self {
        let max = config.max_concurrent.max(1);
        Self {
            semaphore: Arc::new(tokio::sync::Semaphore::new(max)),
            active_containers: Arc::new(RwLock::new(HashMap::new())),
            stats: Arc::new(RwLock::new(SandboxStats::default())),
            config,
        }
    }

    /// 在沙箱中执行命令
    pub async fn execute(
        &self, task_id: &str, command: &[String], working_dir: &Path,
    ) -> SandboxResult {
        let start = std::time::Instant::now();
        let _permit = self.semaphore.acquire().await.expect("closed");
        let container_name = format!("{}{}", self.config.name_prefix, task_id);
        {
            let mut a = self.active_containers.write().await;
            a.insert(task_id.to_string(), (std::time::Instant::now(),
                Duration::from_secs(self.config.timeout_secs)));
        }
        info!("[Sandbox] Starting {} for task {}", container_name, task_id);

        let runtime = self.detect_runtime();
        let args = self.build_docker_args(&container_name, command, working_dir);
        let mut cmd = std::process::Command::new(&runtime);
        cmd.args(&args);

        let output = tokio::time::timeout(
            Duration::from_secs(self.config.timeout_secs),
            tokio::task::spawn_blocking(move || cmd.output()),
        ).await;

        let elapsed = start.elapsed().as_millis() as u64;
        let (success, stdout, stderr, exit_code, error) = match output {
            Ok(Ok(Ok(out))) => {
                let ok = out.status.success();
                (ok, String::from_utf8_lossy(&out.stdout).into(),
                 String::from_utf8_lossy(&out.stderr).into(), out.status.code(), None)
            }
            Ok(Ok(Err(e))) => {
                (false, String::new(), String::new(), None,
                 Some(format!("spawn {} failed: {}", runtime, e)))
            }
            Ok(Err(e)) => {
                (false, String::new(), String::new(), None,
                 Some(format!("join error: {}", e)))
            }
            Err(_) => {
                let _ = self.force_kill(&container_name);
                {
                    let mut s = self.stats.write().await; s.total_timeout += 1;
                }
                (false, String::new(), String::new(), None,
                 Some(format!("timed out after {}s", self.config.timeout_secs)))
            }
        };

        {
            let mut s = self.stats.write().await;
            if success { s.total_completed += 1; } else { s.total_failed += 1; }
        }
        {
            let mut a = self.active_containers.write().await;
            a.remove(task_id);
        }

        info!("[Sandbox] Task {} done in {}ms (ok={})", task_id, elapsed, success);
        SandboxResult { task_id: task_id.into(), success, stdout, stderr,
            exit_code, container_id: Some(container_name), elapsed_ms: elapsed, error }
    }

    fn build_docker_args(&self, name: &str, command: &[String], wd: &Path) -> Vec<String> {
        let mut a = vec!["run".into(), "--rm".into(),
            "--name".into(), name.into(), "--workdir".into(), self.config.work_dir.clone()];
        if self.config.security.no_new_privileges { a.push("--security-opt=no-new-privileges".into()); }
        if self.config.security.read_only_rootfs { a.push("--read-only".into()); }
        if let Some(ref u) = self.config.security.run_as_user { a.push("--user".into()); a.push(u.clone()); }
        if self.config.security.isolate_pid_namespace { a.push("--pid=container".into()); }
        if self.config.security.tmpfs_tmp { a.push("--tmpfs".into()); a.push("/tmp:rw,noexec,nosuid,size=256M".into()); }
        for cap in &self.config.security.drop_capabilities { a.push(format!("--cap-drop={}", cap)); }
        if let Some(ref sc) = self.config.security.seccomp_profile { a.push(format!("--security-opt=seccomp={}", sc)); }
        match self.config.network {
            SandboxNetwork::None => { a.push("--network=none".into()); }
            SandboxNetwork::Host => { a.push("--network=host".into()); }
            SandboxNetwork::DnsOnly => { a.push("--dns=1.1.1.1".into()); a.push("--dns=8.8.8.8".into()); }
            _ => {}
        }
        let r = &self.config.resources;
        a.push(format!("--cpu-shares={}", r.cpu_shares));
        a.push(format!("--memory={}m", r.memory_mb));
        a.push(format!("--memory-swap={}m", r.memory_swap_mb));
        a.push(format!("--pids-limit={}", r.pids_limit));
        for vol in &self.config.volumes {
            let mode = if vol.read_only { "ro" } else { "rw" };
            a.push("-v".into()); a.push(format!("{}:{}:{}", vol.host_path.display(), vol.container_path, mode));
        }
        a.push("-v".into()); a.push(format!("{}:{}:rw", wd.display(), self.config.work_dir));
        for (k, v) in &self.config.env_vars { a.push("-e".into()); a.push(format!("{}={}", k, v)); }
        a.extend(self.config.extra_args.clone());
        a.push(self.config.image.clone());
        a.extend(command.iter().cloned());
        a
    }

    fn detect_runtime(&self) -> String {
        match self.config.runtime {
            SandboxRuntime::Docker => "docker".into(),
            SandboxRuntime::Podman => "podman".into(),
            SandboxRuntime::AutoDetect => {
                if std::process::Command::new("docker").arg("--version").output()
                    .map(|o| o.status.success()).unwrap_or(false) { "docker".into() }
                else if std::process::Command::new("podman").arg("--version").output()
                    .map(|o| o.status.success()).unwrap_or(false) { "podman".into() }
                else { "docker".into() }
            }
        }
    }

    fn force_kill(&self, name: &str) -> Result<(), String> {
        let runtime = self.detect_runtime();
        let _ = std::process::Command::new(&runtime).args(["kill", name]).output();
        Ok(())
    }

    /// 获取统计
    pub async fn get_stats(&self) -> SandboxStats {
        let mut s = self.stats.read().await.clone();
        s.active_containers = self.active_containers.read().await.len();
        s
    }

    /// 检查可用slot
    pub async fn available_slots(&self) -> usize {
        self.semaphore.available_permits()
    }
}

impl Default for SandboxResources {
    fn default() -> Self {
        Self { cpu_shares: 512, memory_mb: 512, memory_swap_mb: 1024, disk_write_bps: 0, disk_read_bps: 0, pids_limit: 100 }
    }
}
impl Default for SandboxSecurity {
    fn default() -> Self {
        Self {
            read_only_rootfs: true, no_new_privileges: true,
            drop_capabilities: vec!["NET_ADMIN".into(),"SYS_ADMIN".into(),"SYS_PTRACE".into(),"SYS_CHROOT".into(),"MKNOD".into(),"SETFCAP".into()],
            seccomp_profile: None, apparmor_profile: None,
            run_as_user: Some("1000:1000".into()),
            isolate_pid_namespace: true, tmpfs_tmp: true,
        }
    }
}
impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            enabled: false, image: "ubuntu:22.04".into(), work_dir: "/workspace".into(),
            volumes: vec![], network: SandboxNetwork::None,
            resources: SandboxResources::default(), security: SandboxSecurity::default(),
            timeout_secs: 600, runtime: SandboxRuntime::AutoDetect,
            name_prefix: "carpai-sb-".into(), max_concurrent: 3,
            start_timeout_secs: 30, auto_remove: true,
            env_vars: HashMap::new(), extra_args: vec![],
        }
    }
}

// ═══════════════════════════════════════════════════════════════
// 更新 AgentIsolationEngine — 整合 Sandbox
// ═══════════════════════════════════════════════════════════════

impl AgentIsolationEngine {
    /// 启用沙箱容器隔离
    pub fn with_sandbox(mut self, sandbox_config: SandboxConfig) -> Self {
        self.default_level = IsolationLevel::Sandbox {
            config: sandbox_config,
        };
        self
    }

    /// 更新后的select_level — 含Sandbox优先级
    pub fn select_level_full(
        &self,
        is_readonly: bool,
        estimated_tokens: usize,
        has_destructive_tools: bool,
        requires_isolation: bool,      // 是否需要完全隔离（如不可信代码）
    ) -> IsolationLevel {
        // 完全隔离需求 → Sandbox
        if requires_isolation {
            if let IsolationLevel::Sandbox { ref config } = self.default_level {
                if config.enabled {
                    return IsolationLevel::Sandbox { config: config.clone() };
                }
            }
        }

        // GPU推理 → Remote
        if has_destructive_tools && self.has_remote() {
            return IsolationLevel::Remote { dispatcher: self.remote_dispatcher().unwrap() };
        }

        // 破坏性操作 + worktree → Worktree
        if has_destructive_tools && self.worktree_manager.is_some() {
            return IsolationLevel::Worktree;
        }

        // 轻量只读 → Pooled
        if is_readonly && estimated_tokens < 5000 {
            return IsolationLevel::Pooled;
        }

        // 一般 → InProcess
        if !has_destructive_tools {
            return IsolationLevel::InProcess;
        }

        self.default_level.clone()
    }
}
