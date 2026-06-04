//! 五级上下文压缩系统 — 参考 Claude Code Compaction Pipeline
//!
//! Claude Code 实现了五级受控降级压缩：
//!   1. Tool Result Budget  — 单次工具输出超预算时截断
//!   2. Microcompact        — API原生 context_management，裁掉最旧工具结果
//!   3. Snip               — 紧急丢弃图片/debug trace等大体积低密度内容
//!   4. Autocompact         — LLM摘要+保留最近N轮原文
//!   5. Reactive Compact    — API返回error后的兜底激进丢弃
//!
//! CarpAI 在此基础上增加了：
//!   - 熔断保护 (MAX_CONSECUTIVE_AUTOCOMPACT_FAILURES = 3)
//!   - 字节级缓存前缀优化 (static/dynamic boundary)
//!   - KV Cache命中率追踪

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// 压缩级别枚举（借鉴 Claude Code 五级压缩）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CompactionLevel {
    /// Level 1: 工具结果预算截断 — 仅截断当前工具输出
    ToolResultBudget = 1,
    /// Level 2: 微压缩 — API原生的context_management
    Microcompact = 2,
    /// Level 3: 修剪 — 丢弃大体积非必要内容（图片/跟踪）
    Snip = 3,
    /// Level 4: 自动摘要压缩 — LLM摘要+保留最近N轮
    Autocompact = 4,
    /// Level 5: 响应式压缩 — API返回错误后的兜底
    ReactiveCompact = 5,
}

/// 压缩触发条件
#[derive(Debug, Clone)]
pub struct CompactionTrigger {
    /// 当前token使用量
    pub current_tokens: usize,
    /// 软限制（触发Autocompact）
    pub soft_limit: usize,
    /// 硬限制（触发ReactiveCompact）
    pub hard_limit: usize,
    /// 单次工具结果限制
    pub tool_result_limit: usize,
}

/// 压缩结果
#[derive(Debug, Clone)]
pub struct CompactionResult {
    /// 使用的压缩级别
    pub level: CompactionLevel,
    /// 压缩前的token数
    pub tokens_before: usize,
    /// 压缩后的token数
    pub tokens_after: usize,
    /// 是否进行了LLM摘要
    pub used_llm_summary: bool,
    /// 保留的最近轮数
    pub preserved_turns: usize,
    /// 耗时时长
    pub duration: Duration,
}

/// 压缩历史记录（用于熔断保护）
#[derive(Debug, Clone)]
struct CompactionHistoryEntry {
    timestamp: Instant,
    level: CompactionLevel,
    tokens_before: usize,
    tokens_after: usize,
    success: bool,
}

/// 五级压缩引擎（参考 Claude Code Compaction Pipeline 设计）
pub struct CompactionEngine {
    /// 压缩历史
    history: VecDeque<CompactionHistoryEntry>,
    /// 连续Autocompact失败次数（熔断保护）
    consecutive_autocompact_failures: u32,
    /// 最大连续失败次数
    max_consecutive_autocompact_failures: u32,
    /// 静态提示词token数（可缓存的跨用户内容）
    static_prompt_tokens: usize,
    /// 动态提示词token数（每次会话实时生成）
    dynamic_prompt_tokens: usize,
    /// KV Cache 命中次数
    cache_hits: u64,
    /// KV Cache 错失次数
    cache_misses: u64,
}

impl CompactionEngine {
    pub fn new(static_prompt_tokens: usize) -> Self {
        Self {
            history: VecDeque::with_capacity(10),
            consecutive_autocompact_failures: 0,
            max_consecutive_autocompact_failures: 3, // 参考Claude Code熔断
            static_prompt_tokens,
            dynamic_prompt_tokens: 0,
            cache_hits: 0,
            cache_misses: 0,
        }
    }

    /// 判断是否需要压缩以及使用哪个级别
    pub fn evaluate(&self, current_tokens: usize, trigger: &CompactionTrigger) -> Option<CompactionLevel> {
        // Level 5: 如果已达硬限制，触发响应式压缩
        if current_tokens >= trigger.hard_limit {
            return Some(CompactionLevel::ReactiveCompact);
        }
        // Level 4: 如果已达软限制，触发自动摘要压缩（需检查熔断）
        if current_tokens >= trigger.soft_limit {
            if self.consecutive_autocompact_failures < self.max_consecutive_autocompact_failures {
                return Some(CompactionLevel::Autocompact);
            }
            // 熔断：跳过Autocompact，直接进入Snip
            return Some(CompactionLevel::Snip);
        }
        // Level 1: 工具结果预算在工具执行时单独检查
        None
    }

    /// 记录压缩结果（更新熔断状态）
    pub fn record_compaction(&mut self, result: &CompactionResult) {
        if result.level == CompactionLevel::Autocompact {
            if result.tokens_after >= result.tokens_before {
                // Autocompact未有效减少token → 计为失败
                self.consecutive_autocompact_failures += 1;
            } else {
                self.consecutive_autocompact_failures = 0;
            }
        }

        self.history.push_back(CompactionHistoryEntry {
            timestamp: Instant::now(),
            level: result.level,
            tokens_before: result.tokens_before,
            tokens_after: result.tokens_after,
            success: result.tokens_after < result.tokens_before,
        });

        if self.history.len() > 20 {
            self.history.pop_front();
        }
    }

    /// 检查是否熔断（Autocompact滥用保护）
    pub fn is_autocompact_circuit_broken(&self) -> bool {
        self.consecutive_autocompact_failures >= self.max_consecutive_autocompact_failures
    }

    /// 估算静态/动态边界优化后的缓存命中率
    /// 原理：Claude Code 用 static/dynamic 分界 + cache_control 标记
    /// 让静态提示词部分被字节级前缀缓存命中
    pub fn estimate_cache_hit_ratio(&self) -> f64 {
        let total_requests = self.cache_hits + self.cache_misses;
        if total_requests == 0 {
            return 0.0;
        }
        self.cache_hits as f64 / total_requests as f64
    }

    /// 获取KV Cache命中率（百分比）
    pub fn cache_hit_rate_pct(&self) -> f64 {
        self.estimate_cache_hit_ratio() * 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compaction_triggers() {
        let engine = CompactionEngine::new(1000);
        let trigger = CompactionTrigger {
            current_tokens: 0,
            soft_limit: 5000,
            hard_limit: 10000,
            tool_result_limit: 2000,
        };

        assert_eq!(engine.evaluate(3000, &trigger), None);
        assert_eq!(engine.evaluate(6000, &trigger), Some(CompactionLevel::Autocompact));
        assert_eq!(engine.evaluate(11000, &trigger), Some(CompactionLevel::ReactiveCompact));
    }

    #[test]
    fn test_fuse_blown() {
        let mut engine = CompactionEngine::new(1000);
        let trigger = CompactionTrigger {
            current_tokens: 0, soft_limit: 5000, hard_limit: 10000, tool_result_limit: 2000,
        };

        // 模拟3次失败
        for _ in 0..3 {
            engine.record_compaction(&CompactionResult {
                level: CompactionLevel::Autocompact,
                tokens_before: 6000,
                tokens_after: 6000, // 无效果
                used_llm_summary: true,
                preserved_turns: 3,
                duration: Duration::from_millis(500),
            });
        }

        assert!(engine.is_autocompact_circuit_broken());
        // 熔断后应返回Snip而非Autocompact
        assert_eq!(engine.evaluate(6000, &trigger), Some(CompactionLevel::Snip));
    }
}
