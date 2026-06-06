//! CostTracker — 实时 Token 成本追踪 + 预算告警
//! 移植自 Claude Code: src/utils/cost-tracker.ts
use std::sync::atomic::{AtomicU64, Ordering};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

/// 成本追踪器
pub struct CostTracker {
    total_input_tokens: AtomicU64,
    total_output_tokens: AtomicU64,
    total_cache_tokens: AtomicU64,
    total_cost_usd: AtomicU64, // 微美元 (millionths of USD)
    budget_limit_usd: AtomicU64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostSnapshot {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub budget_percent: f64,
}

impl CostTracker {
    pub fn new(budget_limit_usd: f64) -> Self {
        Self {
            total_input_tokens: AtomicU64::new(0),
            total_output_tokens: AtomicU64::new(0),
            total_cache_tokens: AtomicU64::new(0),
            total_cost_usd: AtomicU64::new(0),
            budget_limit_usd: AtomicU64::new((budget_limit_usd * 1_000_000.0) as u64),
        }
    }

    /// 记录一次 LLM 调用的 token 用量
    pub fn record(&self, input: u64, output: u64, cache_read: Option<u64>, cache_creation: Option<u64>) {
        self.total_input_tokens.fetch_add(input, Ordering::Relaxed);
        self.total_output_tokens.fetch_add(output, Ordering::Relaxed);
        let cache = cache_read.unwrap_or(0) + cache_creation.unwrap_or(0);
        self.total_cache_tokens.fetch_add(cache, Ordering::Relaxed);

        // 估算成本: 输入 $2/1M tokens, 输出 $6/1M tokens
        let cost = (input as f64 * 2.0 + output as f64 * 6.0) / 1_000_000.0;
        let cost_micro = (cost * 1_000_000.0) as u64;
        self.total_cost_usd.fetch_add(cost_micro, Ordering::Relaxed);

        let snapshot = self.snapshot();
        info!(
            input = input,
            output = output,
            cache = cache,
            cost_usd = format!("{:.6}", snapshot.cost_usd),
            budget_pct = format!("{:.1}", snapshot.budget_percent),
            "Cost recorded"
        );

        if snapshot.budget_percent > 90.0 {
            warn!(
                "⚠️ Budget at {:.1}%! ({:.6} USD of {:.2} USD)",
                snapshot.budget_percent,
                snapshot.cost_usd,
                self.budget_limit_usd.load(Ordering::Relaxed) as f64 / 1_000_000.0
            );
        }
    }

    pub fn snapshot(&self) -> CostSnapshot {
        let input = self.total_input_tokens.load(Ordering::Relaxed);
        let output = self.total_output_tokens.load(Ordering::Relaxed);
        let cache = self.total_cache_tokens.load(Ordering::Relaxed);
        let cost_micro = self.total_cost_usd.load(Ordering::Relaxed);
        let budget = self.budget_limit_usd.load(Ordering::Relaxed).max(1);

        CostSnapshot {
            input_tokens: input,
            output_tokens: output,
            cache_tokens: cache,
            total_tokens: input + output + cache,
            cost_usd: cost_micro as f64 / 1_000_000.0,
            budget_percent: (cost_micro as f64 / budget as f64) * 100.0,
        }
    }

    pub fn reset(&self) {
        self.total_input_tokens.store(0, Ordering::Relaxed);
        self.total_output_tokens.store(0, Ordering::Relaxed);
        self.total_cache_tokens.store(0, Ordering::Relaxed);
        self.total_cost_usd.store(0, Ordering::Relaxed);
    }
}

impl Default for CostTracker {
    fn default() -> Self {
        Self::new(5.0) // 默认 $5 预算
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cost_tracking() {
        let tracker = CostTracker::new(10.0);
        tracker.record(1000, 500, Some(200), None);
        let snap = tracker.snapshot();
        assert_eq!(snap.input_tokens, 1000);
        assert_eq!(snap.output_tokens, 500);
        assert_eq!(snap.cache_tokens, 200);
        assert!(snap.cost_usd > 0.0);
    }

    #[test]
    fn test_budget_alert() {
        let tracker = CostTracker::new(10.0);
        // Simulate heavy usage
        for _ in 0..1000 {
            tracker.record(10000, 5000, None, None);
        }
        let snap = tracker.snapshot();
        assert!(snap.budget_percent > 50.0);
    }
}
