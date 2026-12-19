//! Provider request snapshots and cache diagnostics on the public wire.

use super::{ApiEvent, Value, context_tokens};
use jcode_harness_api::CacheWriteTtls;

fn write_ttls(value: &Value) -> Option<CacheWriteTtls> {
    // An incomplete split is unknown, not a zero count for the missing TTL.
    Some(CacheWriteTtls {
        five_minutes: value["five_minutes"].as_u64()?,
        one_hour: value["one_hour"].as_u64()?,
    })
}

pub(super) fn tokens(session_id: String, event: &Value) -> ApiEvent {
    ApiEvent::TokenUsage {
        session_id,
        input: event["input"].as_u64().unwrap_or(0),
        output: event["output"].as_u64().unwrap_or(0),
        cache_read_input: event["cache_read_input"].as_u64(),
        cache_creation_input: event["cache_creation_input"].as_u64(),
        cache_write_ttls: write_ttls(&event["cache_write_ttls"]),
        effective_budget: context_tokens(&event["effective_budget"]),
    }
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
