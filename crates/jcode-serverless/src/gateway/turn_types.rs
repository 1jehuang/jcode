use super::{TurnUsage, default_provider};

mod tool_scope;
pub use tool_scope::ToolScope;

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
    /// This request and its continuations only. Absent preserves the gateway's
    /// normal tools, while an explicit empty `only` list forbids all tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_scope: Option<ToolScope>,
    /// Only the submitting client can service a speech request, for this turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jarvis: Option<JarvisMode>,
    /// Client permits the user-confirmed feedback tool. Old clients default off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub feedback_enabled: bool,
    /// This turn's submitting client can isolate and render inline_html.
    /// Do not persist this UI capability into the next turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_inline_html: bool,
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
    /// Dated local quota for existing vault identities, never permission to
    /// select, enroll or reprioritize a credential. Absent on older relays.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub account_quota: std::collections::BTreeMap<String, jcode_provider_core::QuotaObservation>,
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

impl TurnRequest {
    pub fn tool_scope(&self) -> Option<&ToolScope> {
        self.context.as_ref()?.tool_scope.as_ref()
    }

    /// A legacy relay can send both a flat preview and an authoritative native
    /// message. Check both before committing an SSE response or a checkpoint.
    pub(super) fn guard_chat_keys(&mut self) -> Result<(), &'static str> {
        use jcode_provider_metadata::{chat_key_warning, is_standalone_api_key};

        if let Some(warning) = chat_key_warning(&self.prompt) {
            return Err(warning);
        }
        let Some(context) = &mut self.context else {
            return Ok(());
        };
        if let Some(current) = &context.current_message
            && let Some(blocks) = current["content"].as_array()
        {
            for block in blocks {
                if block["type"] == "text"
                    && let Some(warning) = block["text"].as_str().and_then(chat_key_warning)
                {
                    return Err(warning);
                }
            }
        }
        // Some clients include failed attempts in their next submission. Don't
        // forward a prior paste or force the user to abandon the conversation.
        for message in &mut context.history {
            if message["role"] == "user"
                && let Some(blocks) = message.get_mut("content").and_then(|v| v.as_array_mut())
            {
                for block in blocks {
                    if block["type"] == "text"
                        && block["text"].as_str().is_some_and(is_standalone_api_key)
                    {
                        block["text"] = "[redacted key]".into();
                    }
                }
            }
        }
        Ok(())
    }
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
