use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredTokenUsage {
    /// Full prompt size resolved per request, before provider identity can change.
    /// Older records lack this and cannot safely reconstruct mixed-provider totals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    /// Wall-clock time for the provider request that produced this usage,
    /// in milliseconds. Raw input for throughput calculations; absent for
    /// older records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_elapsed_ms: Option<u64>,
    /// Missing counters or ambiguous receipts. A numeric zero may stand in for
    /// an unknown counter. A response with no counters has no usage record.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    /// A remote agent relayed only its last provider response. Its counters and
    /// cost may be complete for that response, but cannot cover a turn or session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub response_only: bool,
    /// The provider explicitly reported that the response could not be priced.
    /// Absent for legacy history and calls with no cost observation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unpriced: bool,
    /// Estimated metered API cost for this response, in billionths of a USD.
    /// Absent for legacy, unpriced or non-metered responses, not a zero charge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metered_cost_nanos: Option<u64>,
}

impl StoredTokenUsage {
    /// Never treat a conflicting or incomplete receipt as a measured price.
    pub fn response_cost_nanos(&self) -> Option<u64> {
        self.metered_cost_nanos
            .filter(|_| !self.partial && !self.unpriced)
    }
}
