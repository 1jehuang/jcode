use jcode_message_types::StreamEvent;
use serde_json::Value;

pub(super) fn extract_input_token_detail(usage: &Value, field: &str) -> Option<u64> {
    // Fall back per field: an empty/null Responses detail object should not
    // hide a value reported under the compatibility prompt_tokens_details key.
    ["input_tokens_details", "prompt_tokens_details"]
        .iter()
        .find_map(|key| usage.get(key)?.get(field)?.as_u64())
}

/// Extract provider counters without converting inclusive OpenAI input totals.
pub fn extract_usage_from_response(response: &Value) -> Option<StreamEvent> {
    let usage = response.get("usage")?;
    let input_tokens = usage.get("input_tokens").and_then(|v| v.as_u64());
    let output_tokens = usage.get("output_tokens").and_then(|v| v.as_u64());
    // OpenAI input_tokens is the total, including both cache-read and
    // cache-write subsets. Do not add these details to it or infer writes from
    // an uncached remainder: missing details mean unknown, not zero.
    let cache_read_input_tokens = extract_input_token_detail(usage, "cached_tokens");
    let cache_creation_input_tokens = extract_input_token_detail(usage, "cache_write_tokens");
    if input_tokens.is_some()
        || output_tokens.is_some()
        || cache_read_input_tokens.is_some()
        || cache_creation_input_tokens.is_some()
    {
        Some(StreamEvent::TokenUsage {
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        })
    } else {
        None
    }
}
