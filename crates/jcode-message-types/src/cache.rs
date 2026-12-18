//! Request-scoped observations. Only the comparison and the reason a socket
//! was retired cross the daemon boundary, never prompt hashes or socket IDs.
use serde::{Deserialize, Serialize};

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
