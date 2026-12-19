/// Provider-reported usage for the current attempt of a non-agent completion.
///
/// Streams may report usage more than once (for example a start event with
/// input tokens and a final event with output tokens). These are cumulative
/// snapshots, not deltas. A retry starts a fresh set of counters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimpleCompletionUsage {
    /// Request API transport, not the upstream compute vendor. Determines
    /// whether input already includes cache reads and writes.
    pub request_provider: Option<String>,
    /// Bound transport's counter convention, independent of relay identity.
    pub input_includes_cache: Option<bool>,
    /// Model requested before the call, including private routing aliases.
    pub requested_model: Option<String>,
    /// Actual model explicitly reported by this response, never inferred.
    pub resolved_model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
    /// Earlier measured attempts, in stream order, for telemetry only. The
    /// provider owns ledger settlement even when the draft is rolled back.
    pub rolled_back_attempts: Vec<Self>,
}

/// Normalize optional response metadata without falling back to a configured ID.
pub fn nonempty_response_model(model: Option<&str>) -> Option<&str> {
    model.map(str::trim).filter(|model| !model.is_empty())
}

/// Bounded provider-reported display metadata, not a route spec. Keep
/// unfamiliar model ids, but never pass terminal control characters through.
pub fn display_response_model(model: &str) -> Option<&str> {
    let model = model.trim();
    (!model.is_empty() && model.len() <= 256 && !model.chars().any(char::is_control))
        .then_some(model)
}

impl SimpleCompletionUsage {
    pub fn counters(&self) -> [Option<u64>; 4] {
        [
            self.input_tokens,
            self.output_tokens,
            self.cache_read_input_tokens,
            self.cache_creation_input_tokens,
        ]
    }

    pub fn prompt(&self, provider: &str) -> Option<jcode_message_types::cache::PromptUsage> {
        Some(jcode_message_types::cache::PromptUsage {
            input: self.input_tokens?,
            read: self.cache_read_input_tokens.unwrap_or(0),
            write: self.cache_creation_input_tokens.unwrap_or(0),
            inclusive: self.input_includes_cache.or_else(|| {
                crate::input_includes_cache(self.request_provider.as_deref().unwrap_or(provider))
            }),
        })
    }

    /// Discard response metadata and counters, but not usage already incurred.
    pub fn rollback_attempt(&mut self) {
        let mut previous = std::mem::take(self);
        self.request_provider = previous.request_provider.clone();
        self.requested_model = previous.requested_model.clone();
        // Keep a flat list, not a chain of snapshots with nested histories.
        self.rolled_back_attempts = std::mem::take(&mut previous.rolled_back_attempts);
        if !previous.is_empty() {
            self.rolled_back_attempts.push(previous);
        }
    }

    /// Each observed attempt once, even if the last attempt reported nothing.
    pub fn measured_attempts(&self) -> impl Iterator<Item = &Self> {
        self.rolled_back_attempts
            .iter()
            .chain(std::iter::once(self))
            .filter(|attempt| !attempt.is_empty())
    }

    /// Merge cumulative reports from one attempt. Old snapshots may not
    /// reclassify cache tokens. An absent counter or a placeholder zero
    /// must not rewind a newer input/output count.
    pub fn observe_cumulative(
        &mut self,
        input: Option<u64>,
        output: Option<u64>,
        read: Option<u64>,
        write: Option<u64>,
    ) -> bool {
        let old_input = self.input_tokens.unwrap_or(0);
        let old_output = self.output_tokens.unwrap_or(0);
        let regressed = |n: Option<u64>, old| n.is_some_and(|n| n != 0 && n < old);
        if input.unwrap_or(0) <= old_input
            && output.unwrap_or(0) <= old_output
            && (regressed(input, old_input) || regressed(output, old_output))
        {
            return false;
        }
        self.observe(
            input.map(|n| n.max(old_input)),
            output.map(|n| n.max(old_output)),
            read,
            write,
        );
        true
    }

    pub fn observe(
        &mut self,
        input: Option<u64>,
        output: Option<u64>,
        cache_read: Option<u64>,
        cache_creation: Option<u64>,
    ) {
        if input.is_some() {
            self.input_tokens = input;
        }
        if output.is_some() {
            self.output_tokens = output;
        }
        if cache_read.is_some() {
            self.cache_read_input_tokens = cache_read;
        }
        if cache_creation.is_some() {
            self.cache_creation_input_tokens = cache_creation;
        }
    }

    /// Whether the current attempt lacks counters, independent of earlier ones.
    pub fn is_empty(&self) -> bool {
        self.input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.cache_read_input_tokens.is_none()
            && self.cache_creation_input_tokens.is_none()
    }
}
