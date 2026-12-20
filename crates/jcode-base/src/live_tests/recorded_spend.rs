use super::LiveVerificationCoverageEntry;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(test)]
mod tests;

/// Known subtotals from run-level `spend` metadata. Provider USD and local
/// API-key estimates can describe the same responses and must never be added.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveCoverageRecordedSpend {
    /// Includes entries that explicitly recorded no billable calls.
    pub runs_with_spend: usize,
    pub billable_calls: u64,
    /// Prompt and total tokens already include cache reads and writes.
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub has_token_data: bool,
    pub complete_token_calls: u64,
    pub reported_cost_usd: Option<f64>,
    pub reported_cost_calls: u64,
    /// Estimate for `metered_calls - unpriced_calls` responses, in USD nanos.
    pub metered_cost_nanos: Option<u64>,
    pub metered_calls: u64,
    pub unpriced_calls: u64,
    /// Calls from runs that recorded per-call coverage counts. Older runs and
    /// serialized summaries only supplied subtotals, so default this to zero.
    pub calls_with_coverage_counts: u64,
}

impl LiveCoverageRecordedSpend {
    pub(super) fn from_entries<'a>(
        entries: impl IntoIterator<Item = &'a LiveVerificationCoverageEntry>,
    ) -> Self {
        let mut total = Self::default();
        for spend in entries.into_iter().filter_map(|entry| entry.spend.as_ref()) {
            total.accumulate(spend);
        }
        total
    }

    fn accumulate(&mut self, spend: &Value) {
        let count = |key: &str| spend.get(key).and_then(Value::as_u64);
        let Some(calls) = count("billable_calls") else {
            return;
        };
        self.runs_with_spend += 1;
        if calls == 0 {
            return;
        }
        self.billable_calls = self.billable_calls.saturating_add(calls);
        let coverage = |key| count(key).filter(|n| *n <= calls);
        let complete = coverage("complete_token_calls");
        let reported = coverage("reported_cost_calls");
        if complete.is_some() && reported.is_some() {
            self.calls_with_coverage_counts = self.calls_with_coverage_counts.saturating_add(calls);
        }

        let prompt = count("prompt_tokens").unwrap_or_default();
        let completion = count("completion_tokens").unwrap_or_default();
        let total = count("total_tokens")
            .unwrap_or_default()
            .max(prompt.saturating_add(completion));
        if spend
            .get("has_token_data")
            .and_then(Value::as_bool)
            .unwrap_or(total > 0)
        {
            self.has_token_data = true;
            if prompt.checked_add(completion).is_some()
                && self.total_tokens.checked_add(total).is_some()
            {
                self.complete_token_calls = self
                    .complete_token_calls
                    .saturating_add(complete.unwrap_or_default());
            }
            self.prompt_tokens = self.prompt_tokens.saturating_add(prompt);
            self.completion_tokens = self.completion_tokens.saturating_add(completion);
            self.total_tokens = self.total_tokens.saturating_add(total);
            self.cache_read_input_tokens = self
                .cache_read_input_tokens
                .saturating_add(count("cache_read_input_tokens").unwrap_or_default());
            self.cache_creation_input_tokens = self
                .cache_creation_input_tokens
                .saturating_add(count("cache_creation_input_tokens").unwrap_or_default());
        }

        if let Some(cost) = spend.get("reported_cost_usd").and_then(Value::as_f64)
            && cost >= 0.0
            && reported != Some(0)
        {
            let sum = self.reported_cost_usd.unwrap_or_default() + cost;
            if sum.is_finite() {
                self.reported_cost_usd = Some(sum);
                self.reported_cost_calls = self
                    .reported_cost_calls
                    .saturating_add(reported.unwrap_or_default());
            }
        }

        let metered = coverage("metered_calls").unwrap_or_default();
        let unpriced = count("unpriced_calls").unwrap_or_default();
        self.metered_calls = self.metered_calls.saturating_add(metered);
        if unpriced < metered
            && let Some(nanos) = count("metered_cost_nanos")
            && let Some(sum) = self
                .metered_cost_nanos
                .unwrap_or_default()
                .checked_add(nanos)
        {
            self.metered_cost_nanos = Some(sum);
            self.unpriced_calls = self.unpriced_calls.saturating_add(unpriced);
        } else {
            // A missing or overflowing receipt is not a zero-dollar estimate.
            self.unpriced_calls = self.unpriced_calls.saturating_add(metered);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.runs_with_spend == 0
    }

    fn coverage_label(&self, known: u64, unit: &str) -> String {
        if self.calls_with_coverage_counts < self.billable_calls {
            let legacy = self.billable_calls - self.calls_with_coverage_counts;
            format!(
                " (coverage unknown for {legacy} legacy call{})",
                if legacy == 1 { "" } else { "s" }
            )
        } else if known < self.billable_calls {
            format!(" (partial: {known}/{} {unit})", self.billable_calls)
        } else {
            String::new()
        }
    }

    pub(super) fn append_report(&self, out: &mut String) {
        if self.is_empty() {
            return;
        }
        out.push_str("Recorded spend (current coverage snapshot):\n");
        out.push_str(&format!(
            "  {} run(s) with spend metadata, ",
            self.runs_with_spend
        ));
        if self.billable_calls == 0 {
            out.push_str("no billable API calls observed\n\n");
            return;
        }
        out.push_str(&format!("{} billable API call(s)\n", self.billable_calls));
        if self.has_token_data || self.total_tokens > 0 {
            out.push_str(&format!("  {} tokens", self.total_tokens));
            if self.complete_token_calls == self.billable_calls
                || self.prompt_tokens > 0 && self.completion_tokens > 0
            {
                out.push_str(&format!(
                    " ({} in, {} out)",
                    self.prompt_tokens, self.completion_tokens
                ));
            } else if self.prompt_tokens > 0 {
                out.push_str(&format!(" ({} in)", self.prompt_tokens));
            } else if self.completion_tokens > 0 {
                out.push_str(&format!(" ({} out)", self.completion_tokens));
            }
            out.push_str(&self.coverage_label(self.complete_token_calls, "calls complete"));
            out.push('\n');
            if self.cache_read_input_tokens > 0 || self.cache_creation_input_tokens > 0 {
                out.push_str(&format!(
                    "  cache included in input: {} read, {} written\n",
                    self.cache_read_input_tokens, self.cache_creation_input_tokens
                ));
            }
        } else {
            out.push_str("  token usage: not reported\n");
        }
        if let Some(cost) = self.reported_cost_usd {
            let amount = if cost > 0.0 && cost < 0.000001 {
                cost.to_string()
            } else {
                format!("{cost:.6}")
            };
            out.push_str(&format!(
                "  provider-reported cost: ${amount}{}\n",
                self.coverage_label(self.reported_cost_calls, "calls")
            ));
        } else {
            out.push_str("  provider-reported cost: not reported\n");
        }
        if let Some(nanos) = self.metered_cost_nanos {
            let priced = self.metered_calls.saturating_sub(self.unpriced_calls);
            out.push_str(&format!(
                "  local API-key estimate: ${}.{:09}{}\n",
                nanos / 1_000_000_000,
                nanos % 1_000_000_000,
                self.coverage_label(priced, "calls priced")
            ));
        } else {
            out.push_str("  local API-key estimate: unavailable\n");
        }
        if self.unpriced_calls > 0 {
            out.push_str(&format!(
                "  {} unpriced API-key call(s)\n",
                self.unpriced_calls
            ));
        }
        if self.reported_cost_usd.is_some() && self.metered_cost_nanos.is_some() {
            out.push_str("  Reported costs and estimates may overlap. Do not add them.\n");
        }
        out.push('\n');
    }
}
