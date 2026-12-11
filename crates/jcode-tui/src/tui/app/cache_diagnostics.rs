//! Evidence for cache-loss investigations. These are observations, not a claim
//! that we can inspect or distinguish eviction and routing inside a provider.
use super::*;

/// KV cache baseline tracking and per-turn cache-miss attribution.
///
/// Grouped out of [`App`]. The baseline and pending-request fields drive cache
/// telemetry recording; the turn/call indices and miss samples feed the cache
/// hit/miss attribution surfaced in the info widget.
#[derive(Clone, Debug, Default)]
pub(super) struct KvCacheState {
    pub(super) kv_cache_baseline: Option<KvCacheBaseline>,
    pub(super) pending_kv_cache_request: Option<PendingKvCacheRequest>,
    /// Incremented whenever compaction replaces the provider-facing history.
    /// Pending requests retain the generation they started in so an older
    /// in-flight request cannot restore a stale baseline after compaction.
    pub(super) cache_generation: u64,
    pub(super) current_api_usage_recorded: bool,
    pub(super) kv_cache_turn_number: Option<usize>,
    pub(super) kv_cache_turn_call_index: u16,
    pub(super) kv_cache_miss_samples: Vec<KvCacheMissSample>,
    /// Learned normal tail gap for implicit-cache providers.
    pub(super) kv_cache_tail: crate::kv_cache_monitor::TailGapModel,
    /// Baseline completion time the cold-cache warning was last pushed for.
    ///
    /// The warning fires at most once per cache write: the idle tick warns as
    /// soon as the TTL expires, and the request-start fallback is suppressed
    /// for the same cold period. A newly completed call refreshes the
    /// baseline's `completed_at`, which re-arms the warning automatically.
    pub(super) cold_cache_warned_baseline_completed_at: Option<Instant>,
    /// Number of successful prompt-cache warms observed in this session.
    pub(super) cache_warm_count: u32,
    /// Cumulative dollar cost of prompt-cache warms observed in this session.
    pub(super) cache_warm_total_cost_usd: f64,
    /// Timestamp of the most recent successful prompt-cache warm.
    pub(super) last_cache_warmed_at: Option<Instant>,
    /// Last warm phase reported by the daemon ("streaming" or "idle").
    pub(super) last_cache_warm_phase: Option<String>,
}

impl App {
    pub(super) fn apply_kv_cache_warmed(
        &mut self,
        cache_read_tokens: u64,
        ttl_secs: u64,
        warm_count: u32,
        total_warm_cost_usd: f64,
        phase: String,
    ) -> bool {
        let now = Instant::now();
        if let Some(baseline) = self.kv_cache.kv_cache_baseline.as_mut() {
            baseline.completed_at = now;
            baseline.cache_ttl_secs = Some(ttl_secs);
            if cache_read_tokens > 0 {
                baseline.input_tokens = baseline.input_tokens.max(cache_read_tokens);
            }
        }
        self.kv_cache.cold_cache_warned_baseline_completed_at = None;
        self.kv_cache.cache_warm_count = warm_count;
        self.kv_cache.cache_warm_total_cost_usd = total_warm_cost_usd;
        self.kv_cache.last_cache_warmed_at = Some(now);
        self.kv_cache.last_cache_warm_phase = Some(phase);
        self.last_api_completed = Some(now);
        true
    }

    pub(super) fn append_cache_warmer_stats(&self, lines: &mut Vec<String>) {
        lines.push("KV cache warmer".to_string());
        let warmer_cfg = &crate::config::config().provider;
        lines.push(format!(
            "- configured_mode: {} (idle_max={}m, min_tokens={}, min_savings=${:.2}, quiet_hours={})",
            warmer_cfg.anthropic_cache_warming_mode.as_str(),
            warmer_cfg.anthropic_cache_warming_idle_max_minutes,
            warmer_cfg.anthropic_cache_warming_min_tokens,
            warmer_cfg.anthropic_cache_warming_min_savings_usd,
            warmer_cfg
                .anthropic_cache_warming_quiet_hours
                .as_deref()
                .unwrap_or("off")
        ));
        lines.push(format!(
            "- session_warms_observed: {} (total_cost=${:.4}, last_phase={}, last_warm_age_secs={})",
            self.kv_cache.cache_warm_count,
            self.kv_cache.cache_warm_total_cost_usd,
            self.kv_cache
                .last_cache_warm_phase
                .as_deref()
                .unwrap_or("None"),
            self.kv_cache
                .last_cache_warmed_at
                .map(|t| t.elapsed().as_secs().to_string())
                .unwrap_or_else(|| "None".to_string())
        ));
        lines.push(String::new());
    }

    pub(super) fn kv_cache_diagnostic_fields(
        &self,
        request: &PendingKvCacheRequest,
        prompt_tokens: u64,
    ) -> String {
        let baseline = request.baseline.as_ref();
        let read = self.streaming.streaming_cache_read_tokens;
        let shortfall = baseline
            .zip(read)
            .map(|(b, r)| b.input_tokens.saturating_sub(r));
        let shortfall_pct = baseline
            .zip(shortfall)
            .map(|(b, missing)| ratio_pct(missing, b.input_tokens));
        // Completion-time age includes model generation and tool/transport delay.
        // Keep it in the existing field, but expose the actual observed idle gap.
        let idle_secs = baseline.zip(request.started_at).and_then(|(b, started)| {
            started
                .checked_duration_since(b.completed_at)
                .map(|age| age.as_secs())
        });
        let request_elapsed_ms = request.started_at.map(|start| start.elapsed().as_millis());
        let ttl_state = match (baseline.and_then(|b| b.cache_ttl_secs), idle_secs) {
            (Some(ttl), Some(idle)) if idle >= ttl => "elapsed_at_request_start",
            (Some(_), Some(_)) => "within_at_request_start",
            (Some(_), None) => "request_start_unknown",
            (None, _) => "unknown",
        };
        let route_matches = baseline.map(|b| {
            b.provider == request.provider
                && b.model == request.model
                && b.upstream_provider == request.upstream_provider
        });
        let upstream_matches = baseline.and_then(|b| {
            b.upstream_provider
                .as_ref()
                .zip(request.upstream_provider.as_ref())
                .map(|(previous, current)| previous == current)
        });
        let timing_source = match (request.started_at, self.is_remote) {
            (None, _) => "unavailable",
            (Some(_), true) => "client_request_event",
            (Some(_), false) => "local_request_start",
        };
        let signatures = baseline
            .and_then(|b| b.signature.as_ref())
            .zip(request.signature.as_ref());
        let static_prefix_matches = signatures.map(|(b, r)| {
            b.system_static_hash == r.system_static_hash
                && b.tools_hash == r.tools_hash
                && b.tool_count == r.tool_count
        });
        let generation_matches = baseline.map(|b| b.cache_generation == request.cache_generation);
        let loss_evidence = match (baseline, read, shortfall) {
            (None, _, _) => "no_baseline",
            (_, None, _) => "usage_not_reported",
            (_, _, Some(0)) => "no_shortfall",
            (_, _, Some(n)) if n <= self.kv_cache.kv_cache_tail.tolerance(&request.provider) => {
                "below_miss_threshold"
            }
            _ if generation_matches == Some(false) => "cache_generation_changed",
            _ if route_matches == Some(false) => "route_metadata_changed",
            _ if static_prefix_matches == Some(false)
                || request.baseline_messages_prefix_matches == Some(false) =>
            {
                "local_prefix_changed"
            }
            _ if static_prefix_matches == Some(true)
                && request.baseline_messages_prefix_matches == Some(true) =>
            {
                "unexplained_prefix_shortfall"
            }
            _ => "insufficient_prefix_evidence",
        };
        format!(
            "session_id={:?} baseline_provider={:?} baseline_model={:?} baseline_upstream={:?} \
             cache_generation={} baseline_cache_generation={:?} prompt_tokens={} \
             cache_read_reported={} cache_write_reported={} prefix_shortfall_tokens={:?} prefix_shortfall_pct={:?} \
             idle_before_request_secs={:?} request_elapsed_ms={:?} request_timing_source={} ttl_state={} requested_ttl_secs={:?} \
             route_metadata_matches={:?} upstream_matches={:?} static_prefix_matches={:?} loss_evidence={} eviction_confirmed=false",
            self.kv_cache_session_id(),
            baseline.map(|b| b.provider.as_str()),
            baseline.map(|b| b.model.as_str()),
            baseline.and_then(|b| b.upstream_provider.as_deref()),
            request.cache_generation,
            baseline.map(|b| b.cache_generation),
            prompt_tokens,
            read.is_some(),
            self.streaming.streaming_cache_creation_tokens.is_some(),
            shortfall,
            shortfall_pct,
            idle_secs,
            request_elapsed_ms,
            timing_source,
            ttl_state,
            request.cache_ttl_secs,
            route_matches,
            upstream_matches,
            static_prefix_matches,
            loss_evidence,
        )
    }
}
