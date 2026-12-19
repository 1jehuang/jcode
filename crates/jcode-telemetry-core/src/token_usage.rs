//! Provider-native counters and disjoint token totals for sessions and turns.
use super::{SESSION_STATE, maybe_emit_session_start, update_turn_activity_timestamp};
use std::time::Instant;

/// Provider-reported token usage for one completed provider response.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProviderUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
}

impl ProviderUsage {
    /// Convert provider-native counters to non-overlapping spend buckets.
    /// OpenAI-compatible and Gemini inputs contain their cache subsets, while
    /// Anthropic and Bedrock report uncached input separately. Key on transport,
    /// not model name: OpenRouter can serve Anthropic with inclusive counters.
    pub(super) fn normalized(self, provider: &str) -> Self {
        if jcode_provider_core::input_includes_cache(provider) == Some(true) {
            Self {
                input_tokens: self
                    .input_tokens
                    .saturating_sub(self.cache_read_input_tokens.unwrap_or(0))
                    .saturating_sub(self.cache_creation_input_tokens.unwrap_or(0)),
                ..self
            }
        } else {
            self
        }
    }

    /// Sum the disjoint buckets returned by `normalized`.
    pub(super) fn total_tokens(self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_input_tokens.unwrap_or(0))
            .saturating_add(self.cache_creation_input_tokens.unwrap_or(0))
    }

    pub(super) fn is_zero(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_read_input_tokens.unwrap_or(0) == 0
            && self.cache_creation_input_tokens.unwrap_or(0) == 0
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
    record_usage(
        Some(provider),
        input_tokens,
        output_tokens,
        cache_read_input_tokens,
        cache_creation_input_tokens,
    );
}

/// Compatibility entry point for callers without per-response transport metadata.
pub fn record_token_usage(input: u64, output: u64, read: Option<u64>, write: Option<u64>) {
    record_usage(None, input, output, read, write);
}

fn record_usage(
    provider: Option<&str>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
) {
    if let Ok(mut guard) = SESSION_STATE.lock()
        && let Some(ref mut state) = *guard
    {
        let cache_read = cache_read_input_tokens.unwrap_or(0);
        let cache_creation = cache_creation_input_tokens.unwrap_or(0);
        let usage = ProviderUsage {
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        };
        // Resolve the fallback under the same lock as the update. The global
        // session can change between calls in a multi-agent server.
        let provider = provider.unwrap_or(&state.provider_start);
        let total = usage.normalized(provider).total_tokens();

        state.input_tokens = state.input_tokens.saturating_add(input_tokens);
        state.output_tokens = state.output_tokens.saturating_add(output_tokens);
        state.cache_read_input_tokens = state.cache_read_input_tokens.saturating_add(cache_read);
        state.cache_creation_input_tokens = state
            .cache_creation_input_tokens
            .saturating_add(cache_creation);
        state.total_tokens = state.total_tokens.saturating_add(total);

        if let Some(turn) = state.current_turn.as_mut() {
            turn.input_tokens = turn.input_tokens.saturating_add(input_tokens);
            turn.output_tokens = turn.output_tokens.saturating_add(output_tokens);
            turn.cache_read_input_tokens = turn.cache_read_input_tokens.saturating_add(cache_read);
            turn.cache_creation_input_tokens = turn
                .cache_creation_input_tokens
                .saturating_add(cache_creation);
            turn.total_tokens = turn.total_tokens.saturating_add(total);
            update_turn_activity_timestamp(turn, Instant::now());
        }
    }
    maybe_emit_session_start();
}
