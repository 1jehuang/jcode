use jcode_harness_api::{
    ApiEvent, BatchChildState, CacheWriteTtls, ResponseStats, UsagePricingStatus,
};
use serde_json::Value;

fn context_tokens(value: &Value) -> Option<usize> {
    usize::try_from(value.as_u64()?).ok()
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

/// Project only ordered outcomes from a complete, session-scoped runner report.
pub(super) fn batch(session: &str, p: &Value) -> Option<ApiEvent> {
    let call_id = p["tool_call_id"].as_str()?.trim();
    let calls = p["subcalls"].as_array()?;
    if session.is_empty()
        || p["session_id"].as_str()? != session
        || call_id.is_empty()
        || !(1..=10).contains(&calls.len())
        || p["total"].as_u64()? != calls.len() as u64
    {
        return None;
    }
    let mut states = Vec::with_capacity(calls.len());
    for (i, child) in calls.iter().enumerate() {
        if child["index"].as_u64()? != (i + 1) as u64 {
            return None;
        }
        states.push(match child["state"].as_str()? {
            "running" => BatchChildState::Running,
            "succeeded" => BatchChildState::Succeeded,
            "failed" => BatchChildState::Failed,
            _ => return None,
        });
    }
    let done = states
        .iter()
        .filter(|s| **s != BatchChildState::Running)
        .count();
    if p["completed"].as_u64()? != done as u64 {
        return None;
    }
    let last_completed = p["last_completed"]
        .as_str()
        .filter(|name| {
            done > 0
                && name.len() <= 96
                && calls.iter().zip(&states).any(|(c, s)| {
                    *s != BatchChildState::Running && c["tool_call"]["name"].as_str() == Some(*name)
                })
        })
        .map(str::to_owned);
    Some(ApiEvent::BatchProgress {
        session_id: session.into(),
        call_id: call_id.into(),
        states,
        last_completed,
    })
}
