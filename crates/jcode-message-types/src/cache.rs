//! Request-scoped observations. Only the comparison and the reason a socket
//! was retired cross the daemon boundary, never prompt hashes or socket IDs.
use serde::{Deserialize, Serialize};

/// Cache control metadata for prompt caching.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CacheControl {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

impl CacheControl {
    pub fn ephemeral(ttl: Option<String>) -> Self {
        Self {
            kind: "ephemeral".to_string(),
            ttl,
        }
    }
}

/// Provider-reported parts of cache creation, not additional prompt tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheWriteTtls {
    pub five_minutes: u64,
    pub one_hour: u64,
}

/// Whether native input already includes both cache categories. Only pass
/// transport names or source keys, not the underlying model or vendor.
/// Unknown providers retain the caller's legacy fallback convention.
pub fn input_includes_cache(transport: &str) -> Option<bool> {
    let key = transport.trim().to_ascii_lowercase();
    if key.contains("openai")
        || key.contains("codex")
        || key.contains("openrouter")
        || key.contains("chatgpt")
        || key.contains("copilot")
        || key.contains("gemini")
        || matches!(key.as_str(), "antigravity" | "opencode-go" | "jcode")
    {
        Some(true)
    } else if key.contains("anthropic") || key.contains("claude") || key.contains("bedrock") {
        Some(false)
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireInput {
    pub system: Option<u64>,
    pub tools: Option<u64>,
    pub items: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheObservation {
    /// The canonical full input, not the incremental WebSocket frame.
    Input(WireInput),
    WebSocketReset(WebSocketReset),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSocketReset {
    PrefixChanged,
    MissingCursor,
    InputNotGrowing,
    EmptyDelta,
    IdentityChanged,
    CacheKeyChanged,
    MaxAge,
    HealthCheck,
    ReuseFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WirePrefix {
    Matched,
    InputChanged { index: usize },
    SystemChanged,
    ToolsChanged,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<WirePrefix>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_reset: Option<WebSocketReset>,
}

#[test]
fn kv_cache_raw_observations_are_not_wire_events() {
    let event = crate::StreamEvent::CacheObservation(CacheObservation::Input(WireInput {
        system: Some(11),
        tools: Some(12),
        items: vec![13],
    }));
    assert!(serde_json::to_vec(&event).is_err());
}

#[test]
fn local_metered_cost_cannot_be_serialized_or_injected() {
    for nanos in [None, Some(0), Some(123)] {
        assert!(serde_json::to_vec(&crate::StreamEvent::MeteredCost(nanos)).is_err());
        let value = serde_json::json!({"MeteredCost":nanos});
        assert!(serde_json::from_value::<crate::StreamEvent>(value).is_err());
    }
}
