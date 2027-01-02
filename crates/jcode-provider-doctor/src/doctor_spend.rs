//! Doctor-run reporting is separate from the provider activity ledger. A stage
//! can make several requests, and a paid response can fail a smoke assertion.
use jcode_base::live_tests::LiveVerificationStage;
use jcode_base::message::StreamEvent;
use jcode_base::protocol::UsagePricingStatus;
use jcode_base::provider::SimpleCompletionUsage;
use jcode_base::provider_activity::ResponseUsage;
use serde_json::{Value, json};

/// Observations for a single attempt. Missing counters are not reported zeros.
#[derive(Default)]
pub(crate) struct Call {
    pub counts: ResponseUsage,
    pub total: Option<u64>,
    pub reported_usd: Option<f64>,
    pub accepted: bool,
    // No receipt (e.g. subscription) differs from an unpriced or ambiguous one.
    pub metered: Option<UsagePricingStatus>,
}

impl Call {
    pub fn observe(&mut self, event: &StreamEvent) {
        match event {
            StreamEvent::MeteredCost(nanos) => {
                self.metered = Some(UsagePricingStatus::observe_receipt(self.metered, *nanos));
            }
            StreamEvent::MessageEnd { .. } => self.accepted = true,
            _ => {}
        }
    }

    pub fn observed(&self) -> bool {
        self.accepted || self.counts.has_counts() || self.total.is_some() || self.metered.is_some()
    }
}

/// Native providers own the ledger. Fold their cumulative snapshots into a
/// single diagnostic call at the attempt boundary, including on failure.
#[derive(Default)]
pub(crate) struct NativeCall {
    usage: SimpleCompletionUsage,
    next_layout: Option<bool>,
    call: Call,
}

impl NativeCall {
    pub fn observe(&mut self, event: &StreamEvent) {
        match event {
            StreamEvent::InputIncludesCache(inclusive) => {
                self.next_layout = Some(*inclusive);
            }
            StreamEvent::TokenUsage {
                input_tokens,
                output_tokens,
                cache_read_input_tokens,
                cache_creation_input_tokens,
            } => {
                // A layout belongs to the next snapshot. A stale snapshot must
                // not reclassify an earlier prompt, even via its layout marker.
                let layout = self.next_layout.take();
                if self.usage.observe_cumulative(
                    *input_tokens,
                    *output_tokens,
                    *cache_read_input_tokens,
                    *cache_creation_input_tokens,
                ) && let Some(inclusive) = layout
                {
                    self.usage.input_includes_cache.get_or_insert(inclusive);
                }
            }
            _ => self.call.observe(event),
        }
    }

    pub fn record(mut self, probe: &mut Probe<'_>, transport: &str) {
        let split_cache = self
            .usage
            .prompt(transport)
            .is_some_and(|p| p.inclusive == Some(false));
        self.call.counts = ResponseUsage {
            input: self.usage.input_tokens,
            output: self.usage.output_tokens,
            read: self.usage.cache_read_input_tokens,
            write: self.usage.cache_creation_input_tokens,
            ttls: None,
        };
        probe.record(&self.call, split_cache);
    }
}

/// Known subtotals across actual responses, not successful checkpoints.
/// Prompt and total tokens include reads and writes exactly once.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct DoctorSpend {
    pub billable_calls: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub has_token_data: bool,
    pub complete_token_calls: usize,
    /// USD from response JSON only. Never add a local estimate to this.
    pub reported_cost_usd: Option<f64>,
    pub reported_cost_calls: usize,
    /// Locally priced API-key receipts only. OAuth equivalents are not billed.
    pub metered_cost_nanos: Option<u64>,
    pub metered_calls: usize,
    pub unpriced_calls: usize,
}

impl DoctorSpend {
    fn add(&mut self, call: &Call, split_cache: bool) {
        self.billable_calls += 1;
        let ResponseUsage {
            input,
            output,
            read,
            write,
            ..
        } = call.counts;
        let (read, write) = (read.unwrap_or(0), write.unwrap_or(0));
        let cached = read.saturating_add(write);
        // If the prompt itself is absent, its cache subsets are still a known
        // lower bound. Do not supply that fallback to the actual pricer.
        let prompt = if split_cache {
            input.unwrap_or(0).saturating_add(cached)
        } else {
            input.unwrap_or(cached)
        };
        let completion = output.unwrap_or(0);
        let sum = prompt.saturating_add(completion);
        self.has_token_data |= call.counts.has_counts() || call.total.is_some();
        let total = call.total.unwrap_or(sum).max(sum);
        if input.is_some()
            && output.is_some()
            && prompt.checked_add(completion).is_some()
            && self.total_tokens.checked_add(total).is_some()
            && (!split_cache || input.is_some_and(|i| i.checked_add(cached).is_some()))
            && call.total.is_none_or(|n| n == sum)
            && read.checked_add(write).is_some_and(|n| n <= prompt)
        {
            self.complete_token_calls += 1;
        }
        self.prompt_tokens = self.prompt_tokens.saturating_add(prompt);
        self.completion_tokens = self.completion_tokens.saturating_add(completion);
        self.total_tokens = self.total_tokens.saturating_add(total);
        self.cache_read_input_tokens = self.cache_read_input_tokens.saturating_add(read);
        self.cache_creation_input_tokens = self.cache_creation_input_tokens.saturating_add(write);
        if let Some(usd) = call
            .reported_usd
            .filter(|usd| usd.is_finite() && *usd >= 0.0)
        {
            let amount = self.reported_cost_usd.unwrap_or(0.0) + usd;
            if amount.is_finite() {
                self.reported_cost_usd = Some(amount);
                self.reported_cost_calls += 1;
            }
        }
        if let Some(receipt) = call.metered {
            self.metered_calls += 1;
            if let UsagePricingStatus::Metered { nanos } = receipt
                && let Some(amount) = self.metered_cost_nanos.unwrap_or(0).checked_add(nanos)
            {
                self.metered_cost_nanos = Some(amount);
            } else {
                self.unpriced_calls += 1;
            }
        }
    }

    /// Persist coverage alongside the known subtotals in the diagnostic event.
    pub fn to_json(&self) -> Value {
        json!(self)
    }

    pub fn human_summary(&self) -> String {
        let calls = self.billable_calls;
        if calls == 0 {
            return "no billable API calls observed".into();
        }
        let mut parts = vec![format!(
            "{calls} billable API call{}",
            if calls == 1 { "" } else { "s" }
        )];
        if self.has_token_data {
            let coverage = if self.complete_token_calls == calls {
                ""
            } else {
                "partial: "
            };
            parts.push(format!(
                "{coverage}{} tokens ({} in, {} out)",
                self.total_tokens, self.prompt_tokens, self.completion_tokens
            ));
            if self.cache_read_input_tokens > 0 || self.cache_creation_input_tokens > 0 {
                parts.push(format!(
                    "input includes {} cache read and {} cache write",
                    self.cache_read_input_tokens, self.cache_creation_input_tokens
                ));
            }
        } else {
            parts.push("token usage not reported by provider".into());
        }
        if let Some(cost) = self.reported_cost_usd {
            let coverage = if self.reported_cost_calls == calls {
                String::new()
            } else {
                format!(" (partial: {}/{calls} calls)", self.reported_cost_calls)
            };
            let amount = if cost > 0.0 && cost < 0.000001 {
                cost.to_string()
            } else {
                format!("{cost:.6}")
            };
            parts.push(format!("provider-reported cost ${amount}{coverage}"));
        } else {
            parts.push("cost not reported by provider".into());
        }
        if let Some(nanos) = self.metered_cost_nanos {
            parts.push(format!(
                "local API-key estimate ${:.9} ({}/{calls} calls)",
                nanos as f64 / 1e9,
                self.metered_calls.saturating_sub(self.unpriced_calls)
            ));
        }
        if self.unpriced_calls > 0 {
            parts.push(format!("{} unpriced", self.unpriced_calls));
        }
        parts.join(", ")
    }

    pub(crate) fn probe(&mut self) -> Probe<'_> {
        Probe {
            run: Some(self),
            ..Probe::default()
        }
    }
}

/// Write the diagnostic run as each attempt ends, before content assertions.
/// Standalone probes only need the stage evidence, not a run-wide total.
#[derive(Default)]
pub(crate) struct Probe<'a> {
    run: Option<&'a mut DoctorSpend>,
    stage: DoctorSpend,
    raw_input: Option<u64>,
    saw_output: bool,
    saw_read: bool,
    saw_write: bool,
}

impl Probe<'_> {
    pub fn record(&mut self, call: &Call, split_cache: bool) {
        if call.observed() {
            if let Some(input) = call.counts.input {
                self.raw_input = Some(self.raw_input.unwrap_or(0).saturating_add(input));
            }
            self.saw_output |= call.counts.output.is_some();
            self.saw_read |= call.counts.read.is_some();
            self.saw_write |= call.counts.write.is_some();
            self.stage.add(call, split_cache);
            if let Some(run) = &mut self.run {
                run.add(call, split_cache);
            }
        }
    }

    pub fn attach(&self, mut stage: LiveVerificationStage) -> LiveVerificationStage {
        let spend = &self.stage;
        if spend.has_token_data && !stage.evidence.contains_key("usage") {
            let output = self.saw_output.then_some(spend.completion_tokens);
            let saw_prompt = self.raw_input.is_some() || self.saw_read || self.saw_write;
            stage = stage.with_evidence(
                "usage",
                json!({
                    "input_tokens": self.raw_input,
                    "output_tokens": output,
                    "prompt_tokens": saw_prompt.then_some(spend.prompt_tokens),
                    "completion_tokens": output,
                    "total_tokens": spend.total_tokens,
                    "cache_read_input_tokens": self.saw_read.then_some(spend.cache_read_input_tokens),
                    "cache_creation_input_tokens": self.saw_write.then_some(spend.cache_creation_input_tokens),
                }),
            );
        }
        stage.with_evidence("spend", spend.to_json())
    }
}
