//! Provider request snapshots and cache diagnostics on the public wire.

use super::{ApiEvent, ServerFrame, Value, context_tokens};
use jcode_harness_api::{CacheWriteTtls, ResponseStats, UsagePricingStatus};

/// SDKs retain only the last snapshot. Older daemons can complete another
/// attempt without sending one, leaving the previous attempt's receipt live.
#[derive(Debug, Default)]
pub(super) enum TurnUsage {
    #[default]
    Unseen,
    Current,
    Superseded,
}

impl TurnUsage {
    pub(super) fn next_attempt(&mut self) {
        if matches!(self, Self::Current) {
            *self = Self::Superseded;
        }
    }

    pub(super) fn finish(&mut self, session_id: &str) -> Option<ServerFrame> {
        // Wait for the actual turn terminal: a correction (including explicit
        // zeroes) can still arrive after message_end. No receipt stays absent.
        if !matches!(std::mem::take(self), Self::Superseded) {
            return None;
        }
        Some(ServerFrame::event(ApiEvent::TokenUsage {
            session_id: session_id.to_owned(),
            input: 0,
            output: 0,
            prompt_tokens: None,
            cache_read_input: None,
            cache_creation_input: None,
            cache_write_ttls: None,
            pricing: Some(UsagePricingStatus::Partial),
            effective_budget: None,
        }))
    }
}

fn write_ttls(value: &Value) -> Option<CacheWriteTtls> {
    // An incomplete split is unknown, not a zero count for the missing TTL.
    Some(CacheWriteTtls {
        five_minutes: value["five_minutes"].as_u64()?,
        one_hour: value["one_hour"].as_u64()?,
    })
}

fn pricing(value: &Value) -> Option<UsagePricingStatus> {
    // Older daemons omit coverage. A malformed or unfamiliar receipt must
    // never become a zero estimate. The daemon sends nanos as a JSON u64.
    if value.is_null() {
        return None;
    }
    Some(match (value["status"].as_str(), value["nanos"].as_u64()) {
        (Some("metered"), Some(nanos)) => UsagePricingStatus::Metered { nanos },
        (Some("unpriced"), _) => UsagePricingStatus::Unpriced,
        _ => UsagePricingStatus::Partial,
    })
}

/// The stable event is always one response. The daemon's `response_only`
/// flag limits aggregation, not the validity of this response's receipt.
pub(super) fn tokens(session_id: String, event: &Value) -> ApiEvent {
    let input = event["input"].as_u64();
    let output = event["output"].as_u64();
    let prompt_tokens = event["prompt_tokens"].as_u64();
    let cache_read_input = event["cache_read_input"].as_u64();
    let cache_creation_input = event["cache_creation_input"].as_u64();
    let cache_write_ttls = write_ttls(&event["cache_write_ttls"]);
    // v1 requires numeric input and output. Mark placeholders before filling
    // them in. Optional counters may be absent but must be valid if sent.
    let partial = input.is_none()
        || output.is_none()
        || (!event["prompt_tokens"].is_null() && prompt_tokens.is_none())
        || (!event["cache_read_input"].is_null() && cache_read_input.is_none())
        || (!event["cache_creation_input"].is_null() && cache_creation_input.is_none())
        || (!event["cache_write_ttls"].is_null() && cache_write_ttls.is_none());
    ApiEvent::TokenUsage {
        session_id,
        input: input.unwrap_or(0),
        output: output.unwrap_or(0),
        prompt_tokens,
        cache_read_input,
        cache_creation_input,
        cache_write_ttls,
        pricing: if partial {
            Some(UsagePricingStatus::Partial)
        } else {
            pricing(&event["pricing"])
        },
        effective_budget: context_tokens(&event["effective_budget"]),
    }
}

/// History already contains turn sums. Keep valid fields when another optional
/// metric is malformed, and convert daemon numeric nanos only on public output.
pub(super) fn response_stats(value: &Value) -> Option<ResponseStats> {
    let input_tokens = value["input_tokens"].as_u64();
    let output_tokens = value["output_tokens"].as_u64();
    let complete = input_tokens.is_some() && output_tokens.is_some();
    let stats = ResponseStats {
        duration_secs: value["duration_secs"].as_f64(),
        input_tokens,
        output_tokens,
        prompt_tokens: value["prompt_tokens"].as_u64().filter(|_| complete),
        metered_cost_nanos: value["metered_cost_nanos"].as_u64().filter(|_| complete),
        cache_read_tokens: value["cache_read_tokens"].as_u64(),
        cache_creation_tokens: value["cache_creation_tokens"].as_u64(),
    };
    (stats != ResponseStats::default()).then_some(stats)
}

pub(super) fn cache_miss(session_id: String, event: &Value) -> ApiEvent {
    ApiEvent::KvCacheMiss {
        session_id,
        reason: event["reason"].as_str().unwrap_or("unknown").to_string(),
        harness_caused: event["harness_caused"].as_bool().unwrap_or(false),
        missed_tokens: event["missed_tokens"].as_u64().unwrap_or(0),
        expected_tokens: event["expected_tokens"].as_u64().unwrap_or(0),
        read_tokens: event["read_tokens"].as_u64().unwrap_or(0),
        documented_cause: event["documented_cause"].as_str().map(str::to_string),
        message: event["message"]
            .as_str()
            .unwrap_or("KV cache miss")
            .to_string(),
    }
}
