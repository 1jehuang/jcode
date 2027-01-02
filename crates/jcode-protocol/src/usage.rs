use serde::{Deserialize, Serialize};

/// Coverage of one provider response. A correction replaces a previous
/// snapshot. An absent field is compatible with older daemons, not a price.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum UsagePricingStatus {
    Partial,
    Unpriced,
    /// API-equivalent estimate, never a subscription bill.
    Metered {
        nanos: u64,
    },
}

impl UsagePricingStatus {
    /// Multiple upstream responses cannot be reconciled with one set of
    /// cumulative counters. Neither sum their receipts nor reprice them.
    pub fn observe_receipt(previous: Option<Self>, nanos: Option<u64>) -> Self {
        match (previous, nanos) {
            (Some(_), _) => Self::Partial,
            (None, Some(nanos)) => Self::Metered { nanos },
            (None, None) => Self::Unpriced,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TokenUsageTotals {
    /// Sum of full prompt sizes for requests with cache telemetry. None means
    /// legacy records lack per-request accounting, not that the total is zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_prompt_tokens: Option<u64>,
    /// Number of assistant records with any usage, not a request count.
    pub messages_with_token_usage: usize,
    /// Missing counters, a last-response-only mirror, or an overflowed sum.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    /// Complete sum of the stored API-key estimates. Never inferred from the
    /// current model, and absent for legacy, mixed or incomplete histories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metered_cost_nanos: Option<u64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Input tokens from requests where the provider reported cache telemetry.
    /// This may be lower than `input_tokens` for providers or older sessions that
    /// did not expose cache-read/cache-write fields.
    pub cache_reported_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
}

impl TokenUsageTotals {
    pub fn has_history(self) -> bool {
        self.partial || self.messages_with_token_usage > 0
    }

    /// Combine the per-request cache-aware prompts with the uncached rows.
    /// No single provider's cache convention may be applied to this sum.
    pub fn prompt_tokens(self) -> Option<u64> {
        if self.partial {
            return None;
        }
        self.observed_prompt_tokens()
    }

    /// Measured prompts only. Callers must label partial history as such.
    pub fn observed_prompt_tokens(self) -> Option<u64> {
        if self.messages_with_token_usage == 0 {
            return None;
        }
        let uncached = self
            .input_tokens
            .checked_sub(self.cache_reported_input_tokens)?;
        self.cache_prompt_tokens?.checked_add(uncached)
    }

    pub fn complete_cost_nanos(self) -> Option<u64> {
        if self.partial || self.messages_with_token_usage == 0 {
            return None;
        }
        self.metered_cost_nanos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_totals_keep_legacy_and_invalid_coverage_unknown() {
        let mut totals: TokenUsageTotals = serde_json::from_str(
            r#"{
          "messages_with_token_usage":2,"input_tokens":12,"output_tokens":1,
          "cache_reported_input_tokens":10,"cache_read_input_tokens":8,
          "cache_creation_input_tokens":2
        }"#,
        )
        .unwrap();
        assert_eq!(totals.prompt_tokens(), None);
        assert_eq!(totals.complete_cost_nanos(), None);
        totals.cache_prompt_tokens = Some(20);
        totals.metered_cost_nanos = Some(0);
        assert_eq!(totals.prompt_tokens(), Some(22));
        assert_eq!(totals.complete_cost_nanos(), Some(0));
        totals.cache_prompt_tokens = Some(u64::MAX);
        assert_eq!(totals.prompt_tokens(), None);
        totals.cache_reported_input_tokens = 13;
        assert_eq!(totals.prompt_tokens(), None);
        totals.partial = true;
        assert_eq!(totals.complete_cost_nanos(), None);
        assert_eq!(
            serde_json::from_value::<TokenUsageTotals>(serde_json::to_value(totals).unwrap())
                .unwrap(),
            totals
        );
    }
}
