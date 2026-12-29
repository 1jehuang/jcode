//! ACP v1 prompt totals are disjoint: cached tokens are subsets of input.
//! A usage_update, on the other hand, describes only the current context.
use super::{AcpProfile, ServerEvent, Value, json};
use crate::protocol::UsagePricingStatus;
use crate::provider::SimpleCompletionUsage;

#[derive(Debug, Default)]
struct Call {
    counters: SimpleCompletionUsage,
    prompt: Option<u64>,
    pricing: Option<UsagePricingStatus>,
    ended: bool,
}

#[derive(Debug, Clone, Copy)]
struct Totals {
    input: u64,
    output: u64,
    read: Option<u64>,
    write: Option<u64>,
    metered: Option<u64>,
}

impl Totals {
    fn add(self, next: Self) -> Option<Self> {
        // An absent breakdown in one round makes that metric unknown for
        // the turn. Do not discard the other independently measured totals.
        let sum = |a: Option<u64>, b: Option<u64>| a?.checked_add(b?);
        Some(Self {
            input: self.input.checked_add(next.input)?,
            output: self.output.checked_add(next.output)?,
            read: sum(self.read, next.read),
            write: sum(self.write, next.write),
            metered: sum(self.metered, next.metered),
        })
    }
}

#[derive(Debug, Default)]
pub(super) struct TurnUsage {
    closed: Option<Totals>,
    incomplete: bool,
    call: Call,
    extended: bool,
}

impl TurnUsage {
    pub(super) fn new(profile: AcpProfile) -> Self {
        Self {
            extended: profile.is_extended(),
            ..Self::default()
        }
    }

    fn observed_call(&self) -> bool {
        self.call.ended || !self.call.counters.is_empty()
    }

    // A failed setup can produce several boundaries with no response. Only
    // settle an observed request, not every connection attempt or tool event.
    pub(super) fn begin_call(&mut self) {
        if self.observed_call() {
            self.closed = self.totals();
            self.incomplete |= self.closed.is_none();
        }
        self.call = Call::default();
    }

    /// A new model call started, or the current message ended. MessageEnd can
    /// precede both the last counters and the price, so the boundary has to be
    /// recorded for the next begin_call to settle the observed request. Events
    /// read before our prompt was acknowledged are stale leftovers.
    pub(super) fn on_boundary(&mut self, event: &ServerEvent, acked: bool) {
        if !acked {
            return;
        }
        match event {
            ServerEvent::MessageEnd { .. } => self.message_end(),
            _ => self.begin_call(),
        }
    }

    pub(super) fn message_end(&mut self) {
        // MessageEnd can precede both the last counters and the price.
        self.call.ended = true;
    }

    pub(super) fn observe_snapshot(&mut self, event: &ServerEvent, provider: &str) -> Option<u64> {
        let ServerEvent::TokenUsage {
            input,
            output,
            response_only,
            prompt_tokens,
            cache_read_input,
            cache_creation_input,
            pricing,
            ..
        } = *event
        else {
            return None;
        };
        // A relay may expose only the last RPC, even on older servers that
        // omit the flag. Its explicit context is useful, but its cache layout
        // and the cost and token totals of the whole turn are unknown.
        if response_only || provider.eq_ignore_ascii_case("serverless") {
            self.incomplete = true;
            return prompt_tokens;
        }
        let call = &mut self.call;
        let counts = &mut call.counters;
        if !counts.observe_cumulative(
            Some(input),
            Some(output),
            cache_read_input,
            cache_creation_input,
        ) {
            return None;
        }
        call.pricing = pricing;
        call.prompt = match prompt_tokens {
            Some(prompt) => Some(prompt),
            // A required input of zero may just be the wire placeholder.
            None if pricing == Some(UsagePricingStatus::Partial) => None,
            None => crate::compaction::checked_prompt_tokens(
                provider,
                counts.input_tokens?,
                counts.cache_read_input_tokens,
                counts.cache_creation_input_tokens,
            ),
        };
        call.prompt
    }

    fn totals(&self) -> Option<Totals> {
        if self.incomplete || self.call.pricing == Some(UsagePricingStatus::Partial) {
            return None;
        }
        if !self.observed_call() {
            return self.closed;
        }
        let call = &self.call;
        let next = Totals {
            input: call.prompt?,
            output: call.counters.output_tokens?,
            read: call.counters.cache_read_input_tokens,
            write: call.counters.cache_creation_input_tokens,
            metered: match call.pricing {
                Some(UsagePricingStatus::Metered { nanos }) => Some(nanos),
                _ => None,
            },
        };
        if next.input < call.counters.input_tokens?
            || next
                .read
                .unwrap_or(0)
                .checked_add(next.write.unwrap_or(0))?
                > next.input
        {
            return None;
        }
        self.closed.map_or(Some(next), |prior| prior.add(next))
    }

    pub(super) fn to_acp(&self) -> Option<Value> {
        let totals = self.totals()?;
        let mut usage = json!({
            "totalTokens": totals.input.checked_add(totals.output)?,
            "inputTokens": totals.input,
            "outputTokens": totals.output,
        });
        if let Some(tokens) = totals.read {
            usage["cachedReadTokens"] = tokens.into();
        }
        if let Some(tokens) = totals.write {
            usage["cachedWriteTokens"] = tokens.into();
        }
        // The ACP cost field describes cumulative session cost, not one
        // turn's API-equivalent estimate. Leave standard profiles untouched.
        if self.extended
            && let Some(nanos) = totals.metered
        {
            usage["_meta"] = json!({"jcode": {"meteredCostNanos": nanos.to_string()}});
        }
        Some(usage)
    }
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
