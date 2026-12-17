use super::{TurnUsage, default_provider};

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct TurnRoute {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_method: Option<String>,
}

/// Fixed voice policies only. No client-supplied schemas, service URLs or audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JarvisMode {
    SpokenReplies,
    AlwaysOn,
    AlwaysOnWithCue,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct TurnContext {
    /// Only the submitting client can service a speech request, for this turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jarvis: Option<JarvisMode>,
    /// Client permits the user-confirmed feedback tool. Old clients default off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub feedback_enabled: bool,
    /// Ephemeral handle on the submitting worker, never a vault credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inference_binding: Option<String>,
    /// Agent-native providers expect user messages, not a second tool loop.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worker_owns_loop: bool,
    /// SDKs may execute tools without owning the entire agent loop.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worker_handles_tools: bool,
    /// Session-local worker affinity and telemetry. Never an authorization token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitting_client_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<TurnRoute>,
    /// A default source account may use its existing consented same-provider
    /// pool. Explicit/manual routes and old clients remain exact by default.
    #[serde(default)]
    pub allow_account_failover: bool,
    /// A named account does not imply a model pin. Only an auto-selected
    /// model can be replaced on a definitive pre-stream plan rejection.
    /// Older relays omit this field. Never infer permission from account policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_model_fallback: Option<bool>,
    /// Client policy, independent of permission to change account or model.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retry_recoverable_rate_limits: bool,
    /// Per-session requested effort, applied by the native tenant provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Native application Message values. An explicit empty list starts fresh.
    #[serde(default)]
    pub history: Vec<serde_json::Value>,
    /// A per-conversation override, never a process-global environment change.
    #[serde(default)]
    pub system: Option<String>,
    /// Native current Message, including images and provider/tool content.
    /// Kept separate from history so the current turn is appended exactly once.
    #[serde(default)]
    pub current_message: Option<serde_json::Value>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TurnRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_title: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<TurnContext>,
    #[serde(default = "default_provider")]
    pub provider: String,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TurnResult {
    /// Provider measurements supplied by the trusted turn executor only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TurnUsage>,
    pub response: String,
    /// Complete post-turn native history, committed with the transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<TurnContext>,
    /// Stable vault account key (e.g. `claude:work`, `anthropic-api`) that
    /// actually served this turn after any automatic failover. Display only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_account: Option<String>,
}
