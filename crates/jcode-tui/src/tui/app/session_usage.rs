//! Read-only session accounting. Providers, not UI clients, own the ledger.
use super::*;
use crate::protocol::{TokenUsageTotals, UsagePricingStatus};

/// Live IPC can publish a prompt before the agent accepts the response. Keep
/// the last accepted context separate from spend, which survives a rollback.
#[derive(Debug)]
struct PriorPrompt {
    session_id: Option<String>,
    prompt: Option<u64>,
    optimal: Option<u64>,
    baseline: Option<KvCacheBaseline>,
    completed: Option<Instant>,
    provider: Option<String>,
    model: Option<String>,
}

/// The current request can outlive both the render buffer and the KV cache
/// baseline. Only a real request boundary resets its cumulative counters.
#[derive(Debug, Default)]
pub(super) struct RemoteCallCost {
    pub(super) usage: jcode_provider_core::SimpleCompletionUsage,
    pub(super) prompt_tokens: Option<u64>,
    /// The KV request may already be consumed, or absent on legacy IPC.
    /// Corrections can still amend totals, never the compacted transcript.
    pub(super) prompt_invalidated: bool,
    /// Base before the first report. Corrections replace the entire estimate.
    pub(super) prior_total: Option<(f64, bool)>,
    prior_tokens: Option<(TokenAccounting, bool)>,
    prior_prompt: Option<Box<PriorPrompt>>,
    pub(super) message_ended: bool,
    invalid_tokens: bool,
    withdrawn_baseline: Option<Box<KvCacheBaseline>>,
    /// Timing starts before the first usage report, which may never arrive.
    pub(super) tps_timed: bool,
    pub(super) tps_overflow: bool,
    /// Completed calls and hidden output before generation was timed.
    pub(super) tps_base: Option<(u64, u64)>,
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
    fn add(&mut self, sum: &mut u64, n: u64) {
        *sum = sum.checked_add(n).unwrap_or_else(|| {
            self.invalid_tokens = true;
            // Retain the previously observed subtotal, not a synthetic maximum.
            *sum
        });
    }

    pub(super) fn partial(&self) -> bool {
        self.missing || self.pricing == Some(UsagePricingStatus::Partial)
    }

    pub(super) fn tps_incomplete(&self) -> bool {
        self.incomplete_coverage() || self.tps_overflow
    }

    fn incomplete_coverage(&self) -> bool {
        self.response_only || self.partial()
    }

    fn incomplete_price(&self) -> bool {
        // Cancellation can separate a local receipt from its token frames.
        // A mirror never establishes full cost, even with a priced response.
        self.response_only || self.unpriced || (self.partial() && self.receipt_usd().is_none())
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
        call.prior_prompt = None;
        self.tokens_partial |= call.incomplete_coverage() || call.invalid_tokens;
        self.incomplete |= call.incomplete_price();
    }

    pub(super) fn tokens_partial(&self) -> bool {
        self.tokens_partial
            || self.remote_call.incomplete_coverage()
            || self.remote_call.invalid_tokens
    }

    pub(super) fn price_available(&self) -> bool {
        !self.incomplete && !self.remote_call.incomplete_price()
    }
}

impl App {
    pub(super) fn checkpoint_remote_prompt(&mut self) {
        let call = &self.cost.remote_call;
        if self.is_replay || call.closed || call.prompt_invalidated || call.prior_prompt.is_some() {
            return;
        }
        // Before moving the baseline, give legacy IPC the same comparison
        // point as an explicit KV request. Never copy signatures per frame.
        if self.kv_cache.pending_kv_cache_request.is_none()
            && self.kv_cache.kv_cache_baseline.is_some()
        {
            self.kv_cache.pending_kv_cache_request = Some(self.fallback_pending_kv_cache_request());
        }
        self.cost.remote_call.prior_prompt = Some(Box::new(PriorPrompt {
            session_id: self.kv_cache_session_id(),
            prompt: self.last_turn_input_tokens,
            optimal: self.token_accounting.cache_next_optimal_input_tokens,
            baseline: self.kv_cache.kv_cache_baseline.take(),
            completed: self.last_api_completed.take(),
            provider: self.last_api_completed_provider.take(),
            model: self.last_api_completed_model.take(),
        }));
    }

    fn restore_remote_prompt(&mut self, retry: bool) {
        // A rolled-back silent MessageEnd was not an accepted response. Its
        // missing report is provisional even if compaction fenced the prompt.
        let call = &mut self.cost.remote_call;
        if retry && call.message_ended && call.prior_tokens.is_none() && !self.is_replay {
            call.missing = false;
        }
        let Some(prior) = call.prior_prompt.take() else {
            return;
        };
        if self.cost.remote_call.prompt_invalidated
            || prior.session_id != self.kv_cache_session_id()
        {
            return;
        }
        let provisional = self
            .kv_cache
            .kv_cache_baseline
            .take()
            .or_else(|| self.cost.remote_call.withdrawn_baseline.take().map(|b| *b));
        self.streaming.streaming_input_tokens = 0;
        self.streaming.streaming_cache_read_tokens = None;
        self.streaming.streaming_cache_creation_tokens = None;
        self.streaming.streaming_usage_call_reset_pending = true;
        self.streaming.streaming_context_stale = prior.prompt.is_none();
        self.last_turn_input_tokens = prior.prompt;
        self.last_api_completed = prior.completed;
        self.last_api_completed_provider = prior.provider;
        self.last_api_completed_model = prior.model;
        self.token_accounting.cache_next_optimal_input_tokens = prior.optimal;
        self.kv_cache.kv_cache_baseline = prior.baseline;
        if retry
            && let Some(failed) = provisional
            && let Some(signature) = failed.signature
        {
            self.stage_remote_cache_request(
                signature,
                failed.cache_ttl_secs,
                self.kv_cache_baseline_for_current_session(),
            );
        }
    }

    pub(super) fn finish_failed_remote_call(&mut self) {
        // An interrupt during subsequent tool work must not undo a completed
        // response. Only an explicit rollback can reject it after MessageEnd.
        if !self.cost.remote_call.closed && !self.cost.remote_call.message_ended {
            self.restore_remote_prompt(false);
            self.streaming.response_output.reset();
            self.kv_cache.pending_kv_cache_request = None;
            self.kv_cache.current_api_usage_recorded = false;
        }
        self.cost.settle_remote_call();
    }

    pub(super) fn broadcast_stream_usage(&self) {
        let [
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        ] = self.cost.remote_call.usage.counters();
        self.broadcast_debug(crate::tui::backend::DebugEvent::TokenUsage {
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        });
    }

    pub(super) fn replace_usage_state(&mut self, state: CostState) {
        let clear_debug_usage = !self.cost.remote_call.usage.is_empty();
        self.cost = state;
        if clear_debug_usage {
            self.broadcast_stream_usage();
        }
    }

    /// A terminal response or a replacement with no prompt supersedes the
    /// previous measurement. A request start alone (possibly cancelled) does not.
    pub(super) fn withdraw_stream_prompt(&mut self) {
        self.streaming.streaming_context_stale = true;
        self.streaming.streaming_input_tokens = 0;
        self.streaming.streaming_cache_read_tokens = None;
        self.streaming.streaming_cache_creation_tokens = None;
        self.last_turn_input_tokens = None;
        self.retire_cache_baseline();
    }

    /// A split prompt can be measured even when none of it is reusable.
    pub(super) fn retire_cache_baseline(&mut self) {
        self.last_api_completed = None;
        self.last_api_completed_provider = None;
        self.last_api_completed_model = None;
        self.token_accounting.cache_next_optimal_input_tokens = None;
        if let Some(baseline) = self.kv_cache.kv_cache_baseline.take()
            && self.kv_cache.current_api_usage_recorded
            && baseline.cache_generation == self.kv_cache.cache_generation
        {
            // Keep only this call's metadata for a possible late correction.
            self.cost.remote_call.withdrawn_baseline = Some(Box::new(baseline));
        }
    }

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
        let usage = &self.cost.remote_call.usage;
        if usage.input_includes_cache.is_some()
            && let Some(prompt) = usage.prompt("")
        {
            return prompt.reusable();
        }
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

    /// Start of a user turn, before the provider can be polled. A rejected
    /// request must leave the last accepted prompt and cache TTL intact.
    pub(super) fn begin_inline_turn_usage(&mut self) {
        self.reset_streaming_tps();
        self.mark_stream_usage_call_boundary();
        self.upstream_provider = None;
        self.status_detail = None;
    }

    pub(super) fn mark_stream_usage_call_boundary(&mut self) {
        self.kv_cache.pending_kv_cache_request = None;
        self.reset_usage_attempt();
        self.cost.remote_call.prompt_invalidated = false;
    }

    /// Daemon network recovery skips RetryRollback when no draft was rendered.
    /// A usage frame can still have arrived. Repeated notices during backoff
    /// must not reset a fresh attempt or undo a response accepted before tools.
    pub(super) fn retry_provisional_remote_usage(&mut self, seen: &mut u64) {
        let call = &self.cost.remote_call;
        if !self.is_replay && !call.closed && !call.message_ended && call.prior_tokens.is_some() {
            self.rollback_usage_attempt();
            *seen = 0;
        }
    }

    /// A retry keeps the prompt signature and any compaction fence, but not
    /// the previous connection's wire evidence, serving route or preview.
    pub(super) fn rollback_usage_attempt(&mut self) {
        self.serving_route = None;
        self.upstream_provider = None;
        self.pause_streaming_tps(false);
        self.streaming.response_output.reset();
        self.restore_remote_prompt(true);
        self.reset_usage_attempt();
        if let Some(signature) = self
            .kv_cache
            .pending_kv_cache_request
            .as_mut()
            .and_then(|request| request.signature.as_mut())
        {
            signature.wire = Default::default();
        }
    }

    fn reset_usage_attempt(&mut self) {
        let call = &self.cost.remote_call;
        let clear_debug_usage = !call.usage.is_empty();
        let prompt_invalidated = call.prompt_invalidated;
        self.streaming.streaming_tps_incomplete |= call.tps_timed && call.tps_incomplete();
        self.cost.settle_remote_call();
        self.cost.remote_call = RemoteCallCost {
            prompt_invalidated,
            ..Default::default()
        };
        if clear_debug_usage {
            self.broadcast_stream_usage();
        }
        self.expire_hosted_serving();
        self.kv_cache.current_api_usage_recorded = false;
        self.streaming.streaming_output_tokens = 0;
        self.streaming.streaming_usage_call_reset_pending = true;
    }

    pub(super) fn add_live_tokens(&mut self, input: u64, output: u64) {
        self.cost.observed_tokens = true;
        let live = &mut self.token_accounting;
        let call = &mut self.cost.remote_call;
        call.add(&mut live.total_input_tokens, input);
        call.add(&mut live.total_output_tokens, output);
    }

    pub(super) fn add_cache_counters(&mut self, prompt: Option<u64>, optimal: Option<u64>) {
        let live = &mut self.token_accounting;
        let stream = &self.streaming;
        let call = &mut self.cost.remote_call;
        let input = stream.streaming_input_tokens;
        let read = stream.streaming_cache_read_tokens;
        let write = stream.streaming_cache_creation_tokens;
        // A cache-only report is useful evidence but not a measured prompt.
        // With contradictory buckets keep native input, never a heuristic
        // sum or a saturated value. Unknown denominators stay unknown.
        let observed = prompt.unwrap_or_else(|| {
            live.cache_prompt_incomplete = true;
            if input > 0 {
                input
            } else {
                read.unwrap_or(0)
                    .checked_add(write.unwrap_or(0))
                    .unwrap_or(0)
            }
        });
        call.add(&mut live.total_cache_prompt_tokens, observed);
        call.add(&mut live.total_cache_reported_input_tokens, input);
        call.add(&mut live.total_cache_read_tokens, read.unwrap_or(0));
        call.add(&mut live.total_cache_creation_tokens, write.unwrap_or(0));
        // Yield counts reads only from calls that had a nonzero optimal denominator.
        if let Some(optimal) = optimal.filter(|optimal| *optimal > 0) {
            call.add(&mut live.total_cache_optimal_input_tokens, optimal);
            call.add(&mut live.total_cache_optimal_read_tokens, read.unwrap_or(0));
        }
        live.cache_prompt_incomplete |= call.invalid_tokens;
        live.last_cache_reported_input_tokens = if prompt.is_some() {
            Some(input)
        } else {
            call.usage.input_tokens
        };
        live.last_cache_prompt_tokens = prompt;
        live.last_cache_read_tokens = read;
        live.last_cache_creation_tokens = write;
        live.last_cache_optimal_input_tokens = optimal;
    }

    /// Rebuild from the pre-call totals, not positive deltas. Never replay the
    /// miss diagnostics or revive a baseline invalidated by compaction.
    pub(super) fn replace_live_snapshot(&mut self, seen: &mut u64) {
        use crate::tui::TuiState;
        self.checkpoint_remote_prompt();
        let call = &mut self.cost.remote_call;
        let [input, output, read, write] = call.usage.counters();
        let has_input = input.is_some();
        let input = input.unwrap_or(0);
        let output = output.unwrap_or(0);
        let (prior, observed) = call.prior_tokens.get_or_insert_with(|| {
            let mut prior = self.token_accounting.clone();
            // A silent MessageEnd can precede the first usage frame.
            if let Some(prompt) = &call.prior_prompt {
                prior.cache_next_optimal_input_tokens = prompt.optimal;
            }
            (prior, self.cost.observed_tokens)
        });
        self.token_accounting = prior.clone();
        self.cost.observed_tokens = *observed;
        let measured = !call.usage.is_empty();
        let cached = read.is_some() || write.is_some();
        // For old live IPC only an explicit transport may explain a cached
        // input count. A replay's final provider is not the original route.
        let cached_sum = read.unwrap_or(0).checked_add(write.unwrap_or(0));
        let checked = if !has_input {
            None
        } else if let Some(prompt) = call.prompt_tokens {
            cached_sum
                .filter(|&sum| {
                    sum <= prompt && (prompt == input || input.checked_add(sum) == Some(prompt))
                })
                .map(|_| prompt)
        } else if self.is_replay {
            (!cached).then_some(input)
        } else {
            call.usage
                .prompt(self.remote_provider_name.as_deref().unwrap_or(""))
                .and_then(|p| p.checked_tokens())
        };
        call.invalid_tokens = checked.is_none();
        call.missing |= checked.is_none();
        if checked.is_none() {
            call.prompt_tokens = None;
        }
        self.streaming.streaming_usage_call_reset_pending = true;
        self.apply_stream_usage_input_report(Some(input), read, write);
        self.streaming.streaming_output_tokens = output;
        self.accumulate_streaming_output_tokens(output, seen);
        if measured {
            self.add_live_tokens(input, output);
        }
        self.reprice_remote_call();
        if !matches!(checked, Some(1..)) || self.cost.remote_call.prompt_invalidated {
            // Keep native buckets, even on partial snapshots, without turning
            // them into a fresh prompt. A valid late correction can still
            // restore this request's original (not renewed) timestamp.
            if cached {
                self.add_cache_counters(checked, None);
            }
            let explicit_zero = checked == Some(0) && !self.cost.remote_call.prompt_invalidated;
            self.withdraw_stream_prompt();
            if explicit_zero {
                self.cost.remote_call.prompt_tokens = Some(0);
                self.streaming.streaming_context_stale = false;
                self.last_turn_input_tokens = Some(0);
            }
            return;
        }
        if self.kv_cache.current_api_usage_recorded {
            if cached {
                self.add_cache_counters(
                    checked,
                    self.token_accounting.cache_next_optimal_input_tokens,
                );
            }
            let reusable = self.stream_reusable_tokens();
            self.token_accounting.cache_next_optimal_input_tokens = None;
            let baseline = self
                .kv_cache
                .kv_cache_baseline
                .take()
                .or_else(|| self.cost.remote_call.withdrawn_baseline.take().map(|b| *b));
            let Some(mut baseline) = baseline.filter(|b| {
                b.cache_generation == self.kv_cache.cache_generation
                    && b.session_id == self.kv_cache_session_id()
            }) else {
                self.withdraw_stream_prompt();
                return;
            };
            baseline.input_tokens = reusable;
            self.kv_cache.kv_cache_baseline = Some(baseline);
            self.token_accounting.cache_next_optimal_input_tokens = Some(reusable);
        } else if !self.record_completed_stream_cache_usage() {
            return;
        }
        self.last_turn_input_tokens = checked;
        if self.stream_reusable_tokens() == 0 {
            self.retire_cache_baseline();
            return;
        }
        self.last_api_completed = self
            .kv_cache
            .kv_cache_baseline
            .as_ref()
            .map(|b| b.completed_at);
        self.last_api_completed_provider = Some(<Self as TuiState>::provider_name(self));
        self.last_api_completed_model = Some(<Self as TuiState>::provider_model(self));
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
        self.replace_usage_state(CostState {
            total_cost: cost.unwrap_or(0) as f64 / 1e9,
            priced: cost.is_some(),
            incomplete: cost.is_none() && totals.has_history(),
            tokens_partial: totals.partial
                || (totals.has_history() && totals.prompt_tokens().is_none()),
            ..Default::default()
        });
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
            self.replace_usage_state(CostState {
                incomplete: legacy.is_some() || has_assistant,
                tokens_partial: legacy.is_none() && has_assistant,
                ..Default::default()
            });
        }
    }

    /// Token counts for display. If only a lower bound is known, callers must
    /// label it as partial. Never add cache details to inclusive input twice.
    pub(super) fn checked_session_tokens(&self) -> Option<(u64, u64)> {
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
        let uncached = live
            .total_input_tokens
            .checked_sub(live.total_cache_reported_input_tokens)?;
        let prompt = live.total_cache_prompt_tokens.checked_add(uncached)?;
        Some((
            input.checked_add(prompt)?,
            output.checked_add(live.total_output_tokens)?,
        ))
    }

    /// The widget uses zero with the partial flag to render `?`, never a
    /// saturated u64 or a closed total for an unrepresentable observation.
    pub(super) fn observed_session_tokens(&self) -> (u64, u64) {
        self.checked_session_tokens().unwrap_or((0, 0))
    }

    pub(super) fn session_tokens_partial(&self) -> bool {
        self.cost.tokens_partial() || self.checked_session_tokens().is_none()
    }
}
