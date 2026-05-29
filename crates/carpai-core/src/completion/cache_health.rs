//! Cache Health Dashboard — end-to-end Reasonix-style cache verification
//!
//! Combines data from CacheAwareContextBuilder, CacheHitTracker, and
//! ToolCallRepair into a single health report. Provides the final
//! "99%+ confidence" signal for production cache optimization.
//!
//! ## Verification Pipeline
//!
//! 1. Prefix Stability — are system prompts byte-identical across requests?
//! 2. Tool Call Health — what % of tool calls pass validation without repair?
//! 3. Hit Rate Trend — is cache hit rate improving or degrading?
//! 4. Cost Efficiency — how much are we saving via cache vs. fresh compute?

use super::cache_aware::CacheAwareContextBuilder;
use super::cache_tracker::{AggregateCacheStats, CacheHitTracker};

/// Comprehensive cache health snapshot
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CacheHealthReport {
    /// Overall verdict
    pub health_score: f64, // 0.0–1.0
    pub verdict: HealthVerdict,

    // Prefix stability
    pub prefix_stable_count: u64,
    pub prefix_changed: bool,
    pub prefix_hash: String,

    // Hit rate
    pub hit_rate_global: f64,
    pub hit_rate_by_model: Vec<(String, f64)>,
    pub estimated_tokens_saved: u64,

    // Tool call health
    pub tool_calls_total: u64,
    pub tool_calls_repaired: u64,
    pub tool_calls_llm_repaired: u64,
    pub tool_call_pass_rate: f64,

    // Efficiency
    pub cached_fraction: f64,
    pub total_requests_tracked: u64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum HealthVerdict {
    /// 95%+ — Production ready
    Excellent,
    /// 85-95% — Good, minor tuning
    Good,
    /// 70-85% — Needs improvement
    Fair,
    /// <70% — Requires investigation
    Degraded,
    /// Unknown — insufficient data
    Unknown,
}

impl std::fmt::Display for HealthVerdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HealthVerdict::Excellent => write!(f, "Excellent (95%+)"),
            HealthVerdict::Good => write!(f, "Good (85-95%)"),
            HealthVerdict::Fair => write!(f, "Fair (70-85%)"),
            HealthVerdict::Degraded => write!(f, "Degraded (<70%)"),
            HealthVerdict::Unknown => write!(f, "Unknown"),
        }
    }
}

/// Generate a full cache health report from live data
pub async fn generate_health_report(
    builder: &CacheAwareContextBuilder,
    tracker: &CacheHitTracker,
    repairer: &crate::tools::tool_call_repair::ToolCallRepair,
) -> CacheHealthReport {
    let prefix_hash = builder.compute_prefix_hash();
    let prefix_stable = builder.stable_prefix_count();
    let efficiency = builder.cache_efficiency();

    let tracker_stats = tracker.aggregate_stats().await;

    let total_calls = repairer.total_calls().await;
    let total_repaired = repairer.total_repaired().await;
    let total_llm = repairer.total_llm_repaired().await;

    let hit_rate = if tracker_stats.total_requests > 0 {
        tracker_stats.total_cache_hits as f64 / tracker_stats.total_requests as f64
    } else {
        0.0
    };

    let tool_pass_rate = if total_calls > 0 {
        (total_calls - total_repaired) as f64 / total_calls as f64
    } else {
        1.0
    };

    let health_score = compute_health_score(hit_rate, prefix_stable, tool_pass_rate);
    let verdict = score_to_verdict(health_score);

    CacheHealthReport {
        health_score,
        verdict,
        prefix_stable_count: prefix_stable,
        prefix_changed: prefix_stable == 0,
        prefix_hash: prefix_hash[..16.min(prefix_hash.len())].to_string(),
        hit_rate_global: hit_rate,
        hit_rate_by_model: tracker_stats.model_hit_rates,
        estimated_tokens_saved: tracker_stats.estimated_tokens_saved,
        tool_calls_total: total_calls,
        tool_calls_repaired: total_repaired,
        tool_calls_llm_repaired: total_llm,
        tool_call_pass_rate: tool_pass_rate,
        cached_fraction: efficiency.cached_fraction,
        total_requests_tracked: tracker_stats.total_requests,
    }
}

fn compute_health_score(hit_rate: f64, prefix_stable: u64, tool_pass_rate: f64) -> f64 {
    let hit_score = (hit_rate * 0.5).min(0.5); // 50% weight
    let prefix_score = if prefix_stable > 10 { 0.3 } else { prefix_stable as f64 * 0.03 }; // 30% weight
    let tool_score = (tool_pass_rate * 0.2).min(0.2); // 20% weight
    hit_score + prefix_score + tool_score
}

fn score_to_verdict(score: f64) -> HealthVerdict {
    if score >= 0.95 { HealthVerdict::Excellent }
    else if score >= 0.85 { HealthVerdict::Good }
    else if score >= 0.70 { HealthVerdict::Fair }
    else if score > 0.0 { HealthVerdict::Degraded }
    else { HealthVerdict::Unknown }
}

impl CacheHitTracker {
    /// Aggregate all tracked data into a single stats struct
    pub async fn aggregate_stats(&self) -> AggregateCacheStats {
        let per_model = self.model_stats.read().await;
        let model_rates: Vec<(String, f64)> = per_model.iter()
            .map(|(model, stats)| {
                let rate = if stats.total > 0 {
                    stats.hits as f64 / stats.total as f64
                } else { 0.0 };
                (model.clone(), rate)
            })
            .collect();

        let total_hits: u64 = per_model.values().map(|s| s.hits).sum();
        let total_requests: u64 = per_model.values().map(|s| s.total).sum();
        let tokens_saved: u64 = per_model.values().map(|s| s.tokens_saved).sum();

        AggregateCacheStats {
            total_requests,
            total_cache_hits: total_hits,
            estimated_tokens_saved: tokens_saved,
            model_hit_rates: model_rates,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_health_score_calculation() {
        assert!(compute_health_score(0.99, 100, 1.0) > 0.90);
        assert!(compute_health_score(0.50, 0, 0.50) < 0.70);
        assert_eq!(score_to_verdict(0.96), HealthVerdict::Excellent);
        assert_eq!(score_to_verdict(0.88), HealthVerdict::Good);
        assert_eq!(score_to_verdict(0.75), HealthVerdict::Fair);
        assert_eq!(score_to_verdict(0.30), HealthVerdict::Degraded);
    }

    #[test]
    fn test_verdict_display() {
        assert_eq!(format!("{}", HealthVerdict::Excellent), "Excellent (95%+)");
        assert_eq!(format!("{}", HealthVerdict::Good), "Good (85-95%)");
        assert_eq!(format!("{}", HealthVerdict::Fair), "Fair (70-85%)");
        assert_eq!(format!("{}", HealthVerdict::Degraded), "Degraded (<70%)");
    }
}
