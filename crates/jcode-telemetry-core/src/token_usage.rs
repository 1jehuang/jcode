//! Provider-native counters and disjoint token totals for sessions and turns.
use super::{SESSION_STATE, maybe_emit_session_start, update_turn_activity_timestamp};
use std::time::Instant;

/// Numeric input and output for one provider response. Pass partial counters
/// directly to `record_response_usage` since converting here fills gaps with zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProviderUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
}

impl From<[Option<u64>; 4]> for ProviderUsage {
    fn from([input, output, read, write]: [Option<u64>; 4]) -> Self {
        Self {
            input_tokens: input.unwrap_or(0),
            output_tokens: output.unwrap_or(0),
            cache_read_input_tokens: read,
            cache_creation_input_tokens: write,
        }
    }
}

impl From<ProviderUsage> for [Option<u64>; 4] {
    fn from(usage: ProviderUsage) -> Self {
        [
            Some(usage.input_tokens),
            Some(usage.output_tokens),
            usage.cache_read_input_tokens,
            usage.cache_creation_input_tokens,
        ]
    }
}

impl ProviderUsage {
    fn checked_prompt(self, provider: &str, includes_cache: Option<bool>) -> Option<u64> {
        jcode_provider_core::SimpleCompletionUsage {
            input_tokens: Some(self.input_tokens),
            input_includes_cache: includes_cache,
            cache_read_input_tokens: self.cache_read_input_tokens,
            cache_creation_input_tokens: self.cache_creation_input_tokens,
            ..Default::default()
        }
        .prompt(provider)?
        .checked_tokens()
    }

    /// Compute disjoint buckets using the request's transport, not its model.
    pub(super) fn normalized(
        counters: [Option<u64>; 4],
        provider: &str,
        includes_cache: Option<bool>,
    ) -> Option<Self> {
        let mut usage = Self::from(counters);
        // Only an omitted input lets v2 report cache buckets on their own.
        // A measured zero still bounds the subsets of an inclusive prompt.
        if counters[0].is_some() {
            usage.input_tokens = usage
                .checked_prompt(provider, includes_cache)?
                .checked_sub(usage.cache_read_input_tokens.unwrap_or(0))?
                .checked_sub(usage.cache_creation_input_tokens.unwrap_or(0))?;
        }
        Some(usage)
    }

    /// Sum the disjoint observed buckets, not an estimate of absent fields.
    pub(super) fn total_tokens(self) -> Option<u64> {
        self.input_tokens
            .checked_add(self.output_tokens)?
            .checked_add(self.cache_read_input_tokens.unwrap_or(0))?
            .checked_add(self.cache_creation_input_tokens.unwrap_or(0))
    }

    /// Preserve native input on the session and turn, but count cache subsets
    /// only once in their totals, including for a delegated transport.
    pub fn record_session(self, provider: &str, includes_cache: Option<bool>) {
        record_usage(self, |_| self.lifecycle_total(provider, includes_cache));
    }

    /// Lifecycle coverage requires both input and output, unlike v2 reports.
    pub fn record_observation(
        provider: &str,
        counters: [Option<u64>; 4],
        includes_cache: Option<bool>,
    ) {
        let counts = Self::from(counters);
        if counters[0].is_some() && counters[1].is_some() {
            counts.record_session(provider, includes_cache);
        } else {
            record_usage(counts, |_| None);
        }
    }

    /// A remote agent mirrors at most one response, not its whole turn. Keep
    /// native observations for diagnostics, but never present them as totals.
    /// Call even for a silent attempt, with `ProviderUsage::default()`.
    pub fn record_mirrored_session(self) {
        record_usage(self, |_| None);
    }

    fn lifecycle_total(self, provider: &str, includes_cache: Option<bool>) -> Option<u64> {
        if provider == "serverless" {
            return None;
        }
        self.checked_prompt(provider, includes_cache)?
            .checked_add(self.output_tokens)
    }
}

/// Session and turn input fields retain their provider-native legacy shape.
/// Only the total is disjoint. Use the actual transport for each call rather
/// than assuming the starting or final provider served the entire session.
pub fn record_token_usage_for_provider(
    provider: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
) {
    ProviderUsage {
        input_tokens,
        output_tokens,
        cache_read_input_tokens,
        cache_creation_input_tokens,
    }
    .record_session(provider, None);
}

/// Compatibility entry point for callers without per-response transport metadata.
pub fn record_token_usage(input: u64, output: u64, read: Option<u64>, write: Option<u64>) {
    let usage = ProviderUsage {
        input_tokens: input,
        output_tokens: output,
        cache_read_input_tokens: read,
        cache_creation_input_tokens: write,
    };
    record_usage(usage, |provider| usage.lifecycle_total(provider, None));
}

fn record_usage(usage: ProviderUsage, total: impl FnOnce(&str) -> Option<u64>) {
    if let Ok(mut guard) = SESSION_STATE.lock()
        && let Some(ref mut state) = *guard
    {
        let input_tokens = usage.input_tokens;
        let output_tokens = usage.output_tokens;
        let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
        let cache_creation = usage.cache_creation_input_tokens.unwrap_or(0);
        // Resolve the fallback under the same lock as the update. The global
        // session can change between calls in a multi-agent server.
        let total = total(&state.provider_start);
        // Once coverage is lost, later calls cannot fill the gap.
        let accumulate = |prior: Option<u64>| prior?.checked_add(total?);

        state.input_tokens = state.input_tokens.saturating_add(input_tokens);
        state.output_tokens = state.output_tokens.saturating_add(output_tokens);
        state.cache_read_input_tokens = state.cache_read_input_tokens.saturating_add(cache_read);
        state.cache_creation_input_tokens = state
            .cache_creation_input_tokens
            .saturating_add(cache_creation);
        state.total_tokens = accumulate(state.total_tokens);

        if let Some(turn) = state.current_turn.as_mut() {
            turn.input_tokens = turn.input_tokens.saturating_add(input_tokens);
            turn.output_tokens = turn.output_tokens.saturating_add(output_tokens);
            turn.cache_read_input_tokens = turn.cache_read_input_tokens.saturating_add(cache_read);
            turn.cache_creation_input_tokens = turn
                .cache_creation_input_tokens
                .saturating_add(cache_creation);
            turn.total_tokens = accumulate(turn.total_tokens);
            update_turn_activity_timestamp(turn, Instant::now());
        }
    }
    maybe_emit_session_start();
}
