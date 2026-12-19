//! Read-only session accounting. Providers, not UI clients, own the ledger.
use super::*;
use crate::protocol::{TokenUsageTotals, UsagePricingStatus};

/// The current request can outlive both the render buffer and the KV cache
/// baseline. Only a real request boundary resets its cumulative counters.
#[derive(Debug, Default)]
pub(super) struct RemoteCallCost {
    pub(super) usage: jcode_provider_core::SimpleCompletionUsage,
    pub(super) prompt_tokens: Option<u64>,
    /// Base before the first report. Corrections replace the entire estimate.
    pub(super) prior_total: Option<f64>,
    pub(super) pricing: Option<UsagePricingStatus>,
    /// This measurement is the final response of a potentially multi-call
    /// remote turn, not a contribution to a complete session total.
    pub(super) response_only: bool,
    pub(super) tier: Option<String>,
    pub(super) cache_write_ttls: Option<crate::message::CacheWriteTtls>,
    pub(super) unpriced: bool,
    pub(super) missing: bool,
    pub(super) closed: bool,
}

impl RemoteCallCost {
    pub(super) fn partial(&self) -> bool {
        self.missing || self.pricing == Some(UsagePricingStatus::Partial)
    }

    fn incomplete_coverage(&self) -> bool {
        self.response_only || self.partial()
    }

    pub(super) fn receipt_usd(&self) -> Option<f64> {
        match self.pricing {
            Some(UsagePricingStatus::Metered { nanos }) => Some(nanos as f64 / 1e9),
            _ => None,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct CostState {
    pub(super) total_cost: f64,
    pub(super) remote_call: RemoteCallCost,
    pub(super) incomplete: bool,
    pub(super) tokens_partial: bool,
    /// A measured zero is not an empty session.
    pub(super) observed_tokens: bool,
    /// Distinguish a known free request from no price observation at all.
    pub(super) priced: bool,
    pub(super) cached_rates: Option<crate::provider::pricing::UsagePricing>,
    pub(super) cached_price_model: Option<String>,
}

impl CostState {
    pub(super) fn settle_remote_call(&mut self) {
        let call = &mut self.remote_call;
        call.closed = true;
        self.tokens_partial |= call.incomplete_coverage();
        self.incomplete |= call.unpriced || call.incomplete_coverage();
    }

    pub(super) fn tokens_partial(&self) -> bool {
        self.tokens_partial || self.remote_call.incomplete_coverage()
    }

    pub(super) fn price_available(&self) -> bool {
        !self.incomplete && !self.remote_call.unpriced && !self.remote_call.incomplete_coverage()
    }
}

impl App {
    /// Prefer the request's transport over its current display label. In
    /// replay, native input is the only safe lower bound without that fact.
    pub(super) fn stream_prompt_tokens(&self) -> u64 {
        self.cost.remote_call.prompt_tokens.unwrap_or_else(|| {
            let stream = &self.streaming;
            if self.is_replay {
                stream.streaming_input_tokens
            } else {
                self.effective_context_tokens_from_usage(
                    stream.streaming_input_tokens,
                    stream.streaming_cache_read_tokens,
                    stream.streaming_cache_creation_tokens,
                )
            }
        })
    }

    pub(super) fn stream_reusable_tokens(&self) -> u64 {
        let stream = &self.streaming;
        if let Some(prompt) = self.cost.remote_call.prompt_tokens {
            let cached = stream
                .streaming_cache_read_tokens
                .unwrap_or(0)
                .saturating_add(stream.streaming_cache_creation_tokens.unwrap_or(0));
            if cached > 0 {
                return if prompt > stream.streaming_input_tokens {
                    cached
                } else {
                    prompt
                };
            }
        }
        crate::compaction::reusable_cache_tokens_from_usage(
            &self.kv_cache_provider_name(),
            stream.streaming_input_tokens,
            stream.streaming_cache_read_tokens,
            stream.streaming_cache_creation_tokens,
        )
    }

    pub(super) fn mark_stream_usage_call_boundary(&mut self) {
        self.cost.settle_remote_call();
        self.cost.remote_call = RemoteCallCost::default();
        self.expire_hosted_serving();
        self.kv_cache.current_api_usage_recorded = false;
        self.streaming.streaming_usage_call_reset_pending = true;
    }

    pub(super) fn add_live_tokens(&mut self, input: u64, output: u64) {
        self.cost.observed_tokens = true;
        let live = &mut self.token_accounting;
        let mut add = |sum: &mut u64, n: u64| {
            *sum = sum.checked_add(n).unwrap_or_else(|| {
                self.cost.tokens_partial = true;
                u64::MAX
            });
        };
        add(&mut live.total_input_tokens, input);
        add(&mut live.total_output_tokens, output);
    }

    /// Only for a discarded transcript, never a render-buffer reset.
    pub(super) fn reset_session_usage(&mut self) {
        self.clear_live_usage_state();
        self.token_accounting = TokenAccounting::default();
        self.remote_total_tokens = None;
        self.remote_token_usage_totals = None;
        self.kv_cache = KvCacheState::default();
        self.last_turn_input_tokens = None;
        self.last_api_completed = None;
        self.last_api_completed_provider = None;
        self.last_api_completed_model = None;
        self.reset_streaming_tps();
    }

    /// Never reprice history using the active model, TTL setting, or account.
    pub(super) fn seed_cost_from_history_totals(&mut self, totals: &TokenUsageTotals) {
        let cost = totals.complete_cost_nanos();
        self.cost = CostState {
            total_cost: cost.unwrap_or(0) as f64 / 1e9,
            priced: cost.is_some(),
            incomplete: cost.is_none() && totals.has_history(),
            tokens_partial: totals.partial
                || (totals.has_history() && totals.prompt_tokens().is_none()),
            ..Default::default()
        };
    }

    pub(super) fn restore_local_usage(&mut self) {
        let totals = self.session.token_usage_totals();
        self.reset_session_usage();
        if totals.has_history() {
            self.apply_history_usage(Some(totals), None, true, false);
        }
    }

    /// `History` always carries full-session totals, even with a delta body.
    /// Re-delivery of the same base during inference must leave the open call
    /// alone. A rewind or replacement, however, can legitimately remove it.
    pub(super) fn apply_history_usage(
        &mut self,
        detailed: Option<TokenUsageTotals>,
        legacy: Option<(u64, u64)>,
        replace: bool,
        has_assistant: bool,
    ) {
        let history = match detailed {
            Some(t) => t.prompt_tokens().map(|n| (n, t.output_tokens)),
            None => legacy,
        };
        if !replace
            && ((detailed.is_none() && legacy.is_none() && !has_assistant)
                || (self.remote_token_usage_totals == detailed
                    && self.remote_total_tokens == history
                    && (detailed.is_some() || legacy.is_some() || self.is_processing)))
        {
            return;
        }
        self.token_accounting = TokenAccounting::default();
        self.remote_total_tokens = history;
        self.remote_token_usage_totals = detailed;
        self.streaming.response_output.reset();
        self.streaming.streaming_usage_call_reset_pending = true;
        self.kv_cache.current_api_usage_recorded = false;
        if let Some(totals) = detailed {
            self.seed_cost_from_history_totals(&totals);
        } else {
            self.cost = CostState {
                incomplete: legacy.is_some() || has_assistant,
                tokens_partial: legacy.is_none() && has_assistant,
                ..Default::default()
            };
        }
    }

    /// Token counts for display. If only a lower bound is known, callers must
    /// label it as partial. Never add cache details to inclusive input twice.
    pub(super) fn observed_session_tokens(&self) -> (u64, u64) {
        let (input, output) = self
            .remote_total_tokens
            .or_else(|| {
                self.remote_token_usage_totals.map(|t| {
                    (
                        t.observed_prompt_tokens().unwrap_or(t.input_tokens),
                        t.output_tokens,
                    )
                })
            })
            .unwrap_or((0, 0));
        let live = &self.token_accounting;
        let prompt = live.total_cache_prompt_tokens.saturating_add(
            live.total_input_tokens
                .saturating_sub(live.total_cache_reported_input_tokens),
        );
        (
            input.saturating_add(prompt),
            output.saturating_add(live.total_output_tokens),
        )
    }
}
