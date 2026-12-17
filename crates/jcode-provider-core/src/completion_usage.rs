/// Provider-reported usage for a non-agent completion.
///
/// Streams may report usage more than once (for example a start event with
/// input tokens and a final event with output tokens). Each field keeps the
/// latest value reported, matching how the agent turn loop treats repeated
/// `TokenUsage` events (they are cumulative snapshots, not deltas).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimpleCompletionUsage {
    /// Model requested before the call, including private routing aliases.
    pub requested_model: Option<String>,
    /// Actual model explicitly reported by this response, never inferred.
    pub resolved_model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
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

    pub fn is_empty(&self) -> bool {
        self.input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.cache_read_input_tokens.is_none()
            && self.cache_creation_input_tokens.is_none()
    }
}
