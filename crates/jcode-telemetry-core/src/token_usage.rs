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

impl ProviderUsage {
    /// Convert provider-native counters to non-overlapping spend buckets.
    /// OpenAI-compatible and Gemini inputs contain their cache subsets, while
    /// Anthropic and Bedrock report uncached input separately. Key on transport,
    /// not model name: OpenRouter can serve Anthropic with inclusive counters.
    pub(super) fn normalized(self, provider: &str, includes_cache: Option<bool>) -> Self {
        if includes_cache.or_else(|| jcode_provider_core::input_includes_cache(provider))
            == Some(true)
        {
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

    /// Preserve native input on the session and turn, but count cache subsets
    /// only once in their totals, including for a delegated transport.
    pub fn record_session(self, provider: &str, includes_cache: Option<bool>) {
        record_usage(Some(provider), includes_cache, self);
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
    record_usage(
        None,
        None,
        ProviderUsage {
            input_tokens: input,
            output_tokens: output,
            cache_read_input_tokens: read,
            cache_creation_input_tokens: write,
        },
    );
}

fn record_usage(provider: Option<&str>, includes_cache: Option<bool>, usage: ProviderUsage) {
    if let Ok(mut guard) = SESSION_STATE.lock()
        && let Some(ref mut state) = *guard
    {
        let input_tokens = usage.input_tokens;
        let output_tokens = usage.output_tokens;
        let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
        let cache_creation = usage.cache_creation_input_tokens.unwrap_or(0);
        // Resolve the fallback under the same lock as the update. The global
        // session can change between calls in a multi-agent server.
        let provider = provider.unwrap_or(&state.provider_start);
        let total = usage.normalized(provider, includes_cache).total_tokens();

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
