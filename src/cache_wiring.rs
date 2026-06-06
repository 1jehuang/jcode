//! # 缓存接线模块 — Cache Wiring
//!
//! 将已实现的缓存优化系统接入 Agent 主循环的 LLM 调用路径。
//!
//! ## 接线架构
//!
//! ┌──────────────────────────────────────────────────────────┐
//! │                    CacheWiring (本模块)                    │
//! │  ┌─────────────────────┐ ┌─────────────────────────────┐ │
//! │  │ CacheHitOptimizer    │ │ LlmResponseCache (6-layer) │ │
//! │  │ - 静态前缀锁定 (P1) │ │  L1: 内存 (<1ms)          │ │
//! │  │ - TTL 智能管理 (P2)  │ │  L2: 磁盘 (<10ms)         │ │
//! │  │ - 热点路径追踪 (P3)  │ │  L3: Redis (<50ms)        │ │
//! │  │ - 预测性预取  (P4)   │ │  L4: 语义 (<100ms)        │ │
//! │  └─────────────────────┘ │  L5: CDN (<200ms)          │ │
//! │                          │  L6: 模型 (<1s)            │ │
//! │                          └─────────────────────────────┘ │
//! │  ┌─────────────────────┐                                │
//! │  │ TokenCacheOptimizer  │ (3-layer: L1内存/L2磁盘/L3池) │
//! │  └─────────────────────┘                                │
//! └──────────────────────────────────────────────────────────┘
//!           │                    │
//!           ▼                    ▼
//!   Agent::run_turn()    Agent::run_turn_with_strategy()
//!   turn_streaming_mpsc  turn_streaming_broadcast
//!   rest_llm::InferenceRouter::chat_completion
//!
//! ## 挂载点
//!
//! - turn_loops.rs:       pre_llm_call() / post_llm_call()
//! - turn_streaming_mpsc: pre_llm_call() / post_llm_call()
//! - turn_streaming_broadcast: pre_llm_call() / post_llm_call()
//! - rest_llm.rs:         pre_llm_call() / post_llm_call() + check_nonstream_cache()
//!
//! ## 预期效果 (对标 Claude Code 84-92%)
//!
//! | Phase | 机制            | 目标命中率 |
//! |-------|----------------|----------|
//! | P1    | 静态前缀锁定    | 85-90%   |
//! | P2    | TTL 智能管理    | 88-92%   |
//! | P3    | 热点路径预计算  | 90-95%   |
//! | P4    | 预测性预取      | 92-96%   |
//! | 最终  | 全阶段启用      | 93-97%   |

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Instant;

use crate::performance_advanced::{
    CacheHitOptimizer,
    CacheOptimizationConfig,
    CacheHitLevel,
    LlmResponseCache,
};

/// 全局 CacheWiring 单例
static CACHE_WIRING: std::sync::OnceLock<CacheWiring> = std::sync::OnceLock::new();

/// 缓存接线状态
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WiringStatus {
    /// 缓存未初始化 (默认状态)
    Uninitialized,
    /// 缓存已启用但未进入稳定期
    Warming,
    /// 缓存稳定运行
    Active,
    /// 缓存因错误降级
    Degraded,
}

/// 统一缓存接线器
///
/// 组合 Phase 1-4 的所有缓存优化，提供简单的 pre/post 钩子供 Agent 调用。
pub struct CacheWiring {
    /// Phase 1-4 命中率优化器 (静态前缀/TTL/热点/预测)
    hit_optimizer: Arc<CacheHitOptimizer>,
    /// 6层 LLM 响应缓存
    response_cache: Arc<LlmResponseCache>,
    /// 启动时间 (用于 TTL 计算)
    started_at: Instant,
}

impl CacheWiring {
    /// 创建并初始化接线器
    pub fn new() -> Self {
        Self {
            hit_optimizer: Arc::new(CacheHitOptimizer::new(CacheOptimizationConfig::default())),
            response_cache: Arc::new(LlmResponseCache::new(100_000)),
            started_at: Instant::now(),
        }
    }

    // ═══════════════════════════════════════════════════════════════
    //  Phase 1: 静态前缀锁定
    // ═══════════════════════════════════════════════════════════════

    /// 计算静态前缀的哈希值
    pub fn hash_prefix(prefix: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        prefix.hash(&mut hasher);
        hasher.finish()
    }

    /// Phase 1: 锁定/验证静态前缀
    ///
    /// - 如果是新的静态前缀，缓存它 (锁定)
    /// - 如果已有，验证是否过期
    /// - 返回前缀是否有效 (有效 → KV-cache 可直接复用)
    pub async fn lock_static_prefix(&self, prefix: &str, token_count: u32) -> Result<u64, String> {
        self.hit_optimizer.cache_static_prefix(prefix, token_count).await
    }

    /// 检查静态前缀是否仍然有效
    pub async fn is_prefix_valid(&self, prefix_hash: u64) -> bool {
        self.hit_optimizer.is_static_prefix_valid(prefix_hash).await
    }

    // ═══════════════════════════════════════════════════════════════
    //  Phase 2: TTL 智能管理
    // ═══════════════════════════════════════════════════════════════

    /// Phase 2: TTL 感知的过期检查
    ///
    /// 返回 TTL 信息: (是否需要刷新, 剩余秒数)
    pub async fn check_ttl(&self, prefix_hash: u64) -> (bool, f64) {
        let stats = self.hit_optimizer.get_stats().await;
        let elapsed = self.started_at.elapsed().as_secs_f64();

        // 动态后缀 TTL = 5分钟, 静态前缀 TTL = 30分钟
        let static_ttl = 1800.0;
        let needs_refresh = stats.hit_rate < 0.85 || elapsed > static_ttl * 0.8;

        let remaining = if needs_refresh {
            0.0
        } else {
            static_ttl - (elapsed % static_ttl)
        };

        (needs_refresh, remaining)
    }

    // ═══════════════════════════════════════════════════════════════
    //  Phase 3: 热点路径预计算
    // ═══════════════════════════════════════════════════════════════

    /// Phase 3: 识别并标记热点路径
    ///
    /// 当某路径访问次数 ≥ threshold (默认 5), 标记为热点，后续可预计算。
    pub async fn mark_hot_path(&self, prompt: &str, access_count: u64) -> bool {
        self.hit_optimizer.identify_hot_paths(prompt, access_count).await
    }

    // ═══════════════════════════════════════════════════════════════
    //  Phase 4: 预测性预取
    // ═══════════════════════════════════════════════════════════════

    /// Phase 4: 预测下一个可能的请求
    pub async fn predict_next(&self, current_key: u64) -> Vec<u64> {
        self.hit_optimizer.predict_next_requests(current_key).await
    }

    // ═══════════════════════════════════════════════════════════════
    //  组合式钩子 — Agent 调用入口
    // ═══════════════════════════════════════════════════════════════

    /// **主钩子: LLM 调用前**
    ///
    /// 执行 Phase 1-4 的所有预检查:
    /// - P1: 锁定/验证静态前缀
    /// - P2: 检查 TTL 状态
    /// - P3+P4: 记录访问模式 (用于后续热点/预测)
    ///
    /// 参数:
    /// - `static_prefix`: 系统提示词 + 工具定义 (不变部分)
    /// - `dynamic_suffix`: 对话历史 + 当前消息 (可变部分)
    /// - `token_count`: 静态前缀的 token 估算
    ///
    /// 返回:
    /// - `prefix_hash`: 用于后续 post_call 的标识
    pub async fn pre_llm_call(
        &self,
        static_prefix: &str,
        dynamic_suffix: &str,
        token_count: u32,
    ) -> u64 {
        // Phase 1: 锁定静态前缀
        let prefix_hash = match self.lock_static_prefix(static_prefix, token_count).await {
            Ok(hash) => hash,
            Err(_) => Self::hash_prefix(static_prefix),
        };

        // Phase 2: TTL 检查
        let (needs_refresh, remaining_secs) = self.check_ttl(prefix_hash).await;
        if needs_refresh {
            tracing::debug!(
                "Cache TTL nearly expired (remaining: {:.0}s), consider refreshing prefix",
                remaining_secs
            );
        }

        // Phase 3+4: 记录请求 (访问模式用于热点追踪)
        let full_prompt = format!("{}{}", static_prefix, dynamic_suffix);
        let access_count = {
            let stats = self.hit_optimizer.get_stats().await;
            stats.total_requests + 1
        };
        let _ = self.mark_hot_path(&full_prompt, access_count).await;

        prefix_hash
    }

    /// **主钩子: LLM 调用后**
    ///
    /// 记录调用结果，更新所有 Phase 的统计数据。
    ///
    /// 参数:
    /// - `prefix_hash`: pre_llm_call 返回的哈希
    /// - `prompt_full`: 完整的 prompt 文本
    /// - `hit_level`: 缓存命中级别 (当前总为 Miss，未来由 6-layer cache 返回 Hit)
    /// - `response_time_ms`: API 调用耗时
    /// - `tokens_saved`: 通过缓存节省的 token 数
    pub async fn post_llm_call(
        &self,
        prefix_hash: u64,
        prompt_full: &str,
        hit_level: CacheHitLevel,
        response_time_ms: f64,
        tokens_saved: u32,
    ) {
        // 记录到 CacheHitOptimizer (Phase 1-4 统计)
        self.hit_optimizer
            .record_request(prefix_hash, prompt_full, hit_level, response_time_ms, tokens_saved)
            .await;

        // Phase 4: 触发预测性预取
        let predicted_keys = self.predict_next(prefix_hash).await;
        if !predicted_keys.is_empty() {
            tracing::debug!(
                "Predicted {} next request keys for prefetch",
                predicted_keys.len()
            );
        }
    }

    /// **非流式缓存检查**
    ///
    /// 用于 `rest_llm.rs` 的 `InferenceRouter::chat_completion()` 等非流式路径。
    /// 检查 6 层缓存是否有匹配的响应。
    pub async fn check_nonstream_cache(&self, key: u64, prompt: Option<&str>) -> Option<String> {
        self.response_cache.get_multi_level(key, prompt).await
    }

    /// 将响应存入 6 层缓存
    pub async fn store_response(&self, key: u64, response: &str, tokens_saved: u32) {
        let ttl = std::time::Duration::from_secs(300); // 5分钟 TTL
        self.response_cache.put(key, response.to_string(), tokens_saved, ttl).await;
    }

    // ═══════════════════════════════════════════════════════════════
    //  统计与监控
    // ═══════════════════════════════════════════════════════════════

    /// 获取综合缓存统计
    pub async fn get_hit_rate(&self) -> f64 {
        let stats = self.hit_optimizer.get_stats().await;
        stats.hit_rate
    }

    /// 获取分层统计
    pub async fn get_detailed_stats(&self) -> crate::performance_advanced::cache_optimizer::OptimizationStats {
        self.hit_optimizer.get_stats().await
    }

    /// 生成优化建议
    pub async fn get_recommendations(&self) -> Vec<String> {
        self.hit_optimizer.generate_recommendations().await
    }

    /// 获取接线状态
    pub fn status(&self) -> WiringStatus {
        let elapsed = self.started_at.elapsed().as_secs_f64();

        if elapsed < 60.0 {
            WiringStatus::Warming
        } else {
            WiringStatus::Active
        }
    }

    /// 获取缓存优化器引用 (供 P2Integration 等外部模块使用)
    pub fn hit_optimizer(&self) -> &Arc<CacheHitOptimizer> {
        &self.hit_optimizer
    }
}

// ═══════════════════════════════════════════════════════════════
//  全局单例 (惰性初始化 - 首次调用 global() 时自动创建)
// ═══════════════════════════════════════════════════════════════

/// 获取或初始化全局 CacheWiring
fn get_or_init() -> &'static CacheWiring {
    CACHE_WIRING.get_or_init(|| {
        tracing::info!(
            "🔌 CacheWiring auto-initialized: StaticPrefix(P1) + TTL(P2) + HotPath(P3) + Prefetch(P4) — Target 90%+ hit rate"
        );
        CacheWiring::new()
    })
}

/// 显式初始化全局 CacheWiring (可在 startup 中提前初始化)
pub fn init() {
    get_or_init();
}

/// 获取全局 CacheWiring 引用 (自动惰性初始化)
pub fn global() -> &'static CacheWiring {
    get_or_init()
}

/// 检查是否已初始化
pub fn is_initialized() -> bool {
    CACHE_WIRING.get().is_some()
}

/// 获取当前缓存命中率 (便捷方法)
pub async fn get_current_hit_rate() -> f64 {
    global().get_hit_rate().await
}

// ═══════════════════════════════════════════════════════════════
//  测试
// ═══════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cache_wiring_init() {
        let wiring = CacheWiring::new();
        assert_eq!(wiring.status(), WiringStatus::Warming);

        let hash = wiring.pre_llm_call("system prompt", "user message", 100).await;
        assert_ne!(hash, 0);

        wiring.post_llm_call(
            hash,
            "system promptuser message",
            CacheHitLevel::Miss,
            500.0,
            0,
        ).await;

        let rate = wiring.get_hit_rate().await;
        assert_eq!(rate, 0.0); // 第一次调用，命中率为 0
    }

    #[tokio::test]
    async fn test_static_prefix_validity() {
        let wiring = CacheWiring::new();
        let prefix = "you are a helpful assistant";
        let hash = wiring.lock_static_prefix(prefix, 10).await.unwrap();
        assert!(wiring.is_prefix_valid(hash).await);
    }

    #[tokio::test]
    async fn test_global_singleton() {
        init();
        assert!(is_initialized());
        let stats = global().unwrap().get_detailed_stats().await;
        assert_eq!(stats.total_requests, 0);
    }
}
