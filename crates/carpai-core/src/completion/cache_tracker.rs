//! Cache Hit Rate Tracker — Prefix-cache efficiency monitoring
//!
//! Tracks DeepSeek-style prefix-cache hit rates per session and model.
//! Inspired by Reasonix's approach of maintaining cache visibility.
//!
//! ## Metrics
//!
//! - **prefix_bytes**: Bytes in the fixed prefix zone (system prompt + tool schemas)
//! - **history_bytes**: Bytes in the append-only history zone
//! - **draft_bytes**: Bytes in the current turn draft zone
//! - **cached_fraction**: Fraction of request bytes that hit cache
//! - **total_tokens_saved**: Estimated tokens not recomputed due to cache

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Per-model cache performance snapshot
#[derive(Debug, Clone)]
pub struct ModelCacheStats {
    pub model: String,
    pub total_requests: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub avg_cached_fraction: f64,
    pub estimated_tokens_saved: u64,
}

/// Cache hit rate tracker — monitor prefix-cache efficiency
pub struct CacheHitTracker {
    stats: Arc<RwLock<TrackerInner>>,
}

struct TrackerInner {
    by_model: HashMap<String, ModelStats>,
    by_session: HashMap<String, SessionCacheState>,
    start_time: Instant,
}

#[derive(Debug, Clone)]
struct ModelStats {
    total_requests: u64,
    cache_hits: u64,
    cache_misses: u64,
    cumulative_cached_fraction: f64,
    tokens_saved: u64,
}

#[derive(Debug, Clone)]
struct SessionCacheState {
    last_prefix_bytes: usize,
    stable_prefix_count: u64,
    total_turns: u64,
    total_prefix_bytes: u64,
}

impl CacheHitTracker {
    pub fn new() -> Self {
        Self {
            stats: Arc::new(RwLock::new(TrackerInner {
                by_model: HashMap::new(),
                by_session: HashMap::new(),
                start_time: Instant::now(),
            })),
        }
    }

    /// Record a request's cache efficiency
    pub async fn record_request(
        &self,
        model: &str,
        prefix_bytes: usize,
        history_bytes: usize,
        draft_bytes: usize,
        session_id: Option<&str>,
    ) {
        let total = prefix_bytes + history_bytes + draft_bytes;
        let cached = prefix_bytes + history_bytes;
        let cached_fraction = if total > 0 { cached as f64 / total as f64 } else { 0.0 };
        let is_cache_hit = cached_fraction > 0.7; // heuristic: >70% cached = hit

        let mut inner = self.stats.write().await;

        // Update per-model stats
        let ms = inner.by_model.entry(model.to_string()).or_insert(ModelStats {
            total_requests: 0, cache_hits: 0, cache_misses: 0,
            cumulative_cached_fraction: 0.0, tokens_saved: 0,
        });
        ms.total_requests += 1;
        ms.cumulative_cached_fraction += cached_fraction;
        if is_cache_hit {
            ms.cache_hits += 1;
        } else {
            ms.cache_misses += 1;
        }
        // Estimate tokens saved: each cached byte ≈ 0.25 tokens
        ms.tokens_saved += (cached as f64 * 0.25) as u64;

        // Update per-session stats
        if let Some(sid) = session_id {
            let sc = inner.by_session.entry(sid.to_string()).or_insert(SessionCacheState {
                last_prefix_bytes: 0, stable_prefix_count: 0,
                total_turns: 0, total_prefix_bytes: 0,
            });
            sc.total_turns += 1;
            if prefix_bytes == sc.last_prefix_bytes && prefix_bytes > 0 {
                sc.stable_prefix_count += 1; // prefix unchanged = stable
            }
            sc.last_prefix_bytes = prefix_bytes;
            sc.total_prefix_bytes += prefix_bytes as u64;
        }
    }

    /// Get per-model cache stats
    pub async fn get_model_stats(&self, model: &str) -> Option<ModelCacheStats> {
        let inner = self.stats.read().await;
        inner.by_model.get(model).map(|ms| ModelCacheStats {
            model: model.to_string(),
            total_requests: ms.total_requests,
            cache_hits: ms.cache_hits,
            cache_misses: ms.cache_misses,
            avg_cached_fraction: if ms.total_requests > 0 {
                ms.cumulative_cached_fraction / ms.total_requests as f64
            } else { 0.0 },
            estimated_tokens_saved: ms.tokens_saved,
        })
    }

    /// Get aggregate stats across all models
    pub async fn aggregate_stats(&self) -> AggregateCacheStats {
        let inner = self.stats.read().await;
        let mut total_requests = 0u64;
        let mut total_hits = 0u64;
        let mut total_saved = 0u64;
        let mut avg_fraction = 0.0f64;
        let mut stable_sessions = 0u64;

        for ms in inner.by_model.values() {
            total_requests += ms.total_requests;
            total_hits += ms.cache_hits;
            total_saved += ms.tokens_saved;
            avg_fraction += ms.cumulative_cached_fraction;
        }

        for sc in inner.by_session.values() {
            if sc.stable_prefix_count > 0 {
                stable_sessions += 1;
            }
        }

        AggregateCacheStats {
            total_requests,
            cache_hit_rate: if total_requests > 0 { total_hits as f64 / total_requests as f64 } else { 0.0 },
            estimated_tokens_saved: total_saved,
            avg_cached_fraction: if total_requests > 0 { avg_fraction / total_requests as f64 } else { 0.0 },
            active_models: inner.by_model.len(),
            active_sessions: inner.by_session.len(),
            stable_prefix_sessions: stable_sessions,
            uptime_secs: inner.start_time.elapsed().as_secs(),
        }
    }
}

/// Aggregate cache statistics across all models
#[derive(Debug, Clone)]
pub struct AggregateCacheStats {
    pub total_requests: u64,
    pub cache_hit_rate: f64,
    pub estimated_tokens_saved: u64,
    pub avg_cached_fraction: f64,
    pub active_models: usize,
    pub active_sessions: usize,
    pub stable_prefix_sessions: u64,
    pub uptime_secs: u64,
}

impl std::fmt::Display for AggregateCacheStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Cache: {:.1}% hit rate ({}/{} reqs) | ~{} tokens saved | {} models, {} sessions | {} stable prefixes | uptime {}s",
            self.cache_hit_rate * 100.0,
            (self.cache_hit_rate * self.total_requests as f64) as u64,
            self.total_requests,
            self.estimated_tokens_saved,
            self.active_models,
            self.active_sessions,
            self.stable_prefix_sessions,
            self.uptime_secs,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_basic_tracking() {
        let tracker = CacheHitTracker::new();
        tracker.record_request("deepseek-v4", 500, 2000, 100, Some("sess-1")).await;
        tracker.record_request("deepseek-v4", 500, 2000, 150, Some("sess-1")).await;
        tracker.record_request("deepseek-v4", 500, 2150, 80, Some("sess-1")).await;

        let agg = tracker.aggregate_stats().await;
        assert_eq!(agg.total_requests, 3);
        assert!(agg.cache_hit_rate > 0.5);

        let ms = tracker.get_model_stats("deepseek-v4").await.unwrap();
        assert_eq!(ms.total_requests, 3);
        assert!(ms.estimated_tokens_saved > 0);
    }

    #[tokio::test]
    async fn test_prefix_stability() {
        let tracker = CacheHitTracker::new();
        for i in 0..5 {
            tracker.record_request("deepseek-v4", 500, 2000 + i * 100, 100, Some("stable-sess")).await;
        }
        let agg = tracker.aggregate_stats().await;
        assert_eq!(agg.stable_prefix_sessions, 1);
    }
}
