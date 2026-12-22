use super::*;

pub(crate) fn provider_model_with_explicit_pin(provider: &dyn Provider) -> String {
    let model = provider.model();
    provider
        .explicit_provider_pin_for_current_model()
        .map(|pin| format!("{model}@{pin}"))
        .unwrap_or(model)
}

pub(crate) fn new_session_provider_key(provider: &dyn Provider) -> Option<String> {
    // This is only for newly created sessions. Saved route/account pins
    // remain untouched and must pass the inference capability guard.
    if provider.name() == "serverless" {
        return Some("serverless".to_string());
    }
    if let Some(label) = provider.oauth_account_label() {
        let method = if provider.name().eq_ignore_ascii_case("openai") {
            "openai-oauth"
        } else {
            "claude-oauth"
        };
        return Some(format!("{method}@{label}"));
    }
    if provider.explicit_provider_pin_for_current_model().is_some() {
        // Provider pins are explicit OpenRouter route identity. Prefer that
        // over ambient runtime env state when a CLI-created Agent snapshots
        // a provider that was configured before the Agent existed.
        return crate::provider::MultiProvider::session_provider_key_for_model_request(
            &provider_model_with_explicit_pin(provider),
            provider.name(),
        );
    }

    crate::session::derive_session_provider_key(provider.name())
}

/// Resolve the exact session provider key and route API method a live provider
/// is currently using. Unlike [`new_session_provider_key`], this reflects the
/// provider's live credential choice (explicit API-key pins and named OAuth
/// accounts) so spawned sessions inherit the route the coordinator actually
/// runs on instead of falling back to the provider default.
pub(crate) fn live_provider_route_identity(
    provider: &dyn Provider,
) -> (Option<String>, Option<String>) {
    let name = provider.name();
    let normalized = name.trim().to_ascii_lowercase();
    if normalized == "serverless" {
        let route = provider.active_route_api_method();
        let provider_key = route.clone().or_else(|| Some("serverless".to_string()));
        return (provider_key, route);
    }
    if let Some(method) = provider.active_route_api_method() {
        if method == crate::subscription_catalog::JCODE_ROUTE_API_METHOD {
            return (Some("jcode".to_string()), Some(method));
        }
        let model = provider_model_with_explicit_pin(provider);
        let request = crate::provider::MultiProvider::model_switch_request_for_session_route(
            &model,
            None,
            Some(method.as_str()),
        );
        let provider_key =
            crate::provider::MultiProvider::session_provider_key_for_model_request(&request, name);
        return (provider_key, Some(method));
    }
    if let Some(label) = provider.oauth_account_label() {
        let method = match normalized.as_str() {
            "openai" => Some("openai-oauth"),
            "claude" | "anthropic" => Some("claude-oauth"),
            _ => None,
        };
        if let Some(method) = method {
            let route = format!("{method}@{label}");
            return (Some(route.clone()), Some(route));
        }
    }
    if provider.explicit_provider_pin_for_current_model().is_some() {
        let model = provider_model_with_explicit_pin(provider);
        let provider_key =
            crate::provider::MultiProvider::session_provider_key_for_model_request(&model, name);
        return (provider_key, None);
    }
    let dual_auth = match normalized.as_str() {
        "openai" => Some(jcode_provider_core::DualAuthProvider::OpenAI),
        "claude" | "anthropic" => Some(jcode_provider_core::DualAuthProvider::Anthropic),
        _ => None,
    };
    if let Some(dual_auth) = dual_auth
        && let Some(credential) = provider.active_resolved_credential()
    {
        let mode = match credential {
            jcode_provider_core::ResolvedCredential::Oauth => jcode_provider_core::AuthMode::Oauth,
            jcode_provider_core::ResolvedCredential::ApiKey => {
                jcode_provider_core::AuthMode::ApiKey
            }
        };
        let route = jcode_provider_core::AuthRoute::new(dual_auth, mode);
        return (
            Some(route.session_provider_key().to_string()),
            Some(route.route_api_method().to_string()),
        );
    }

    (new_session_provider_key(provider), None)
}

fn assistant_output_tail_after(messages: &[StoredMessage], start_index: usize) -> Option<String> {
    messages
        .iter()
        .skip(start_index)
        .rev()
        .filter(|message| message.role == Role::Assistant)
        .find_map(|message| {
            let text = message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(text.as_str()),
                    // Never include tool activity, private reasoning, or results.
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            jcode_swarm_core::normalize_completion_report(Some(text))
        })
}

impl Agent {
    pub(super) fn persist_session_exit(&mut self, status: SessionStatus) {
        // A close normally checkpoints the entire in-memory conversation. An
        // old relay must not replace a newer local route or erase a completed
        // continuation just because its socket closed last.
        if self.provider.name() == "serverless"
            && (crate::server::another_daemon_owns_session(&self.session.id)
                || self.session.relay_storage_changed())
        {
            logging::info(&format!(
                "Skipping stale relay exit save for {}",
                self.session.id
            ));
            return;
        }
        self.persist_soft_interrupt_snapshot();
        if let SessionStatus::Crashed { message } = status {
            self.session.mark_crashed(message);
        } else {
            self.session.mark_closed();
        }
        if !self.session.messages.is_empty() {
            self.persist_session_best_effort("session exit state");
        }
    }

    /// Read-only source for splitting a new session before its first persistence.
    pub(crate) fn session_for_split(&self) -> &Session {
        &self.session
    }

    pub fn session_memory_profile_snapshot(
        &mut self,
    ) -> crate::session::SessionMemoryProfileSnapshot {
        self.session.memory_profile_snapshot()
    }

    pub fn message_count(&self) -> usize {
        self.session.messages.len()
    }

    /// Number of model-visible conversation messages (excludes the immutable
    /// session-context header and internal system reminders).
    pub fn visible_conversation_message_count(&self) -> usize {
        self.session.visible_conversation_message_count()
    }

    /// Role of the most recent model-visible conversation message, if any.
    ///
    /// When this is `User` and the agent is idle, the model still owes a
    /// response for that turn (e.g. the turn errored or was interrupted before
    /// the assistant replied).
    pub fn last_visible_conversation_role(&self) -> Option<Role> {
        self.session
            .visible_conversation_messages()
            .last()
            .map(|message| message.role.clone())
    }

    pub fn last_message_role(&self) -> Option<Role> {
        self.session.messages.last().map(|m| m.role.clone())
    }

    /// Get the text content of the last message (first Text block)
    pub fn last_message_text(&self) -> Option<&str> {
        self.session.messages.last().and_then(|m| {
            m.content.iter().find_map(|block| {
                if let ContentBlock::Text { text, .. } = block {
                    Some(text.as_str())
                } else {
                    None
                }
            })
        })
    }

    /// A failed login or first prompt has no conversation to extract. The
    /// synthetic session context alone can exceed the sidecar's length gate.
    /// Returning an empty transcript also covers the disconnect and stop paths.
    pub fn build_transcript_for_extraction(&self) -> String {
        let messages = self.session.visible_conversation_messages();
        if !messages.iter().any(|msg| {
            msg.role == Role::Assistant
                && msg.content.iter().any(|block| match block {
                    ContentBlock::Text { text, .. } => !text.trim().is_empty(),
                    ContentBlock::ToolUse { .. } => true,
                    _ => false,
                })
        }) {
            return String::new();
        }
        let mut transcript = String::new();
        for msg in messages {
            let role = match msg.role {
                Role::User => "User",
                Role::Assistant => "Assistant",
            };
            transcript.push_str(&format!("**{}:**\n", role));
            for block in &msg.content {
                match block {
                    ContentBlock::Text { text, .. } => {
                        transcript.push_str(text);
                        transcript.push('\n');
                    }
                    ContentBlock::ToolUse { name, .. } => {
                        transcript.push_str(&format!("[Used tool: {}]\n", name));
                    }
                    ContentBlock::ToolResult { content, .. } => {
                        let preview = if content.len() > 200 {
                            format!("{}...", crate::util::truncate_str(content, 200))
                        } else {
                            content.clone()
                        };
                        transcript.push_str(&format!("[Result: {}]\n", preview));
                    }
                    ContentBlock::Reasoning { .. }
                    | ContentBlock::ReasoningTrace { .. }
                    | ContentBlock::AnthropicThinking { .. }
                    | ContentBlock::OpenAIReasoning { .. }
                    | ContentBlock::ToolReference { .. }
                    | ContentBlock::ProviderNative { .. } => {}
                    ContentBlock::Image { .. } => {
                        transcript.push_str("[Image]\n");
                    }
                    ContentBlock::Video { .. } => {
                        transcript.push_str("[Video]\n");
                    }
                    ContentBlock::OpenAICompaction { .. } => {
                        transcript.push_str("[OpenAI native compaction]\n");
                    }
                }
            }
            transcript.push('\n');
        }
        transcript
    }

    pub fn last_assistant_text(&self) -> Option<String> {
        self.session
            .messages
            .iter()
            .rev()
            .find(|msg| msg.role == Role::Assistant)
            .map(|msg| {
                msg.content
                    .iter()
                    .filter_map(|c| {
                        if let ContentBlock::Text { text, .. } = c {
                            Some(text.clone())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
    }

    /// Latest non-empty assistant text added at or after `start_index`.
    pub fn latest_assistant_text_after(&self, start_index: usize) -> Option<String> {
        self.session
            .messages
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, message)| {
                if index < start_index || !matches!(&message.role, Role::Assistant) {
                    return None;
                }

                let text = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let text = text.trim();
                (!text.is_empty()).then(|| text.to_string())
            })
    }

    /// Tail of the latest non-empty assistant text response at or after `start_index`.
    /// Earlier commentary, tool activity, reasoning, and results are excluded.
    pub fn recent_assistant_output_tail_after(&self, start_index: usize) -> Option<String> {
        assistant_output_tail_after(&self.session.messages, start_index)
    }

    /// The final visible assistant prose of this turn (its answer), used for
    /// notification previews. Tool calls and reasoning are excluded.
    pub fn final_assistant_text_after(&self, start_index: usize) -> Option<String> {
        self.session
            .messages
            .iter()
            .skip(start_index)
            .rev()
            .filter(|message| message.role == Role::Assistant)
            .find_map(|message| {
                let text = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. } => Some(text.trim()),
                        _ => None,
                    })
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                (!text.is_empty()).then_some(text)
            })
    }

    pub fn last_upstream_provider(&self) -> Option<String> {
        self.last_upstream_provider
            .clone()
            .or_else(|| self.provider.preferred_provider())
    }

    pub fn last_connection_type(&self) -> Option<String> {
        self.last_connection_type.clone()
    }

    pub fn last_status_detail(&self) -> Option<String> {
        self.last_status_detail.clone()
    }

    pub fn provider_name(&self) -> String {
        // `display_name()` resolves the active runtime profile (e.g. NVIDIA NIM)
        // for the OpenRouter slot; for all other providers it equals `name()`.
        self.provider.display_name()
    }

    /// Reasoning effort the active provider is running with, if any.
    pub fn provider_reasoning_effort(&self) -> Option<String> {
        self.provider.reasoning_effort()
    }

    pub fn provider_model(&self) -> String {
        provider_model_with_explicit_pin(self.provider.as_ref())
    }

    pub(super) fn provider_key_for_new_session(&self) -> Option<String> {
        new_session_provider_key(self.provider.as_ref())
    }

    pub(super) fn uses_local_provider(&self) -> bool {
        !matches!(self.provider.name(), "serverless" | "serverless-byok")
            && !crate::tool::remote_exec::reserved_worker_scope(&self.session.id)
    }

    pub(super) fn unresolved_relay_route(&self) -> bool {
        self.session.provider_key.as_deref() == Some("serverless") && self.uses_local_provider()
    }

    fn restore_relay_route_locally(&mut self) {
        use crate::provider::{MultiProvider, set_model_with_auth_refresh};
        // The runtime badge describes where we are now. Keep the relay key
        // as a non-runnable marker until the exact route is accepted. Older
        // snapshots can carry their only account pin in the provider key.
        self.session.runtime = None;
        if self.session.route_api_method.is_none()
            && let Some(key) = self.session.provider_key.as_deref()
        {
            self.session.route_api_method =
                if jcode_provider_core::oauth_account_label(key).is_some() {
                    Some(key.to_owned())
                } else {
                    jcode_provider_core::AuthRoute::parse_explicit_credential_prefix(key)
                        .map(|route| route.route_api_method().to_owned())
                };
        }
        let model = self
            .session
            .model
            .clone()
            .unwrap_or_else(|| self.provider_model());
        let request = MultiProvider::model_switch_request_for_session_route(
            &model,
            self.session.provider_key.as_deref(),
            self.session.route_api_method.as_deref(),
        );
        // Switching runtimes is not consent to heal an unavailable credential
        // onto a different billing method. Retry the exact route only.
        if let Err(error) = set_model_with_auth_refresh(self.provider.as_ref(), &request) {
            self.session.provider_key = Some("serverless".into());
            logging::error(&format!(
                "Failed to restore hosted model '{model}' locally: {error}"
            ));
            return;
        }
        // Keep the saved account for the lease check. Do not substitute the
        // daemon's default login, even if the provider reports it as active.
        self.session.provider_key =
            MultiProvider::session_provider_key_for_model_request(&request, self.provider.name());
        self.session.model = Some(self.provider_model());
        self.session.allow_account_failover = self.provider.automatic_account_failover();
        self.session.allow_model_fallback = self.provider.automatic_model_fallback();
        self.reconcile_explicit_provider_pin_route();
    }

    /// Re-apply the persisted session model on resume (or attach). A stale
    /// credential pin (the deployment's credential changed type since the
    /// session was created) is recovered onto the usable credential and the
    /// session's route metadata is rewritten to match, so swarm workers and
    /// later resumes inherit the route this session actually runs on.
    pub(crate) fn restore_session_model_from_session(&mut self) {
        if self.uses_local_provider() && self.session.has_serverless_route() {
            return self.restore_relay_route_locally();
        }
        let Some(model) = self.session.model.clone() else {
            self.session.model = Some(self.provider_model());
            if self.session.route_api_method.is_none() {
                self.session.capture_route(self.provider.as_ref());
            }
            return;
        };
        match crate::provider::restore_session_model(
            self.provider.as_ref(),
            &model,
            self.session.provider_key.as_deref(),
            self.session.route_api_method.as_deref(),
            self.session.allow_account_failover,
        ) {
            Ok(restore) => {
                self.session.allow_account_failover = self.provider.automatic_account_failover();
                if self.session.allow_model_fallback && restore.healed_route.is_none() {
                    self.provider.set_automatic_model_fallback_for(
                        &model,
                        self.session.route_api_method.as_deref(),
                    );
                }
                self.session.allow_model_fallback = self.provider.automatic_model_fallback();
                if let Some(healed) = restore.healed_route {
                    logging::warn(&format!(
                        "Session {} route healed: '{}' -> '{}' (provider_key {:?} -> {:?})",
                        self.session.id,
                        healed.stale_request,
                        restore.request,
                        self.session.provider_key,
                        healed.provider_key,
                    ));
                    self.session.provider_key = healed.provider_key;
                    self.session.route_api_method = healed.route_api_method;
                }
                self.reconcile_explicit_provider_pin_route();
            }
            Err(e) => {
                logging::error(&format!(
                    "Failed to restore session model '{}': {}",
                    model, e
                ));
            }
        }
    }

    pub(super) fn reconcile_explicit_provider_pin_route(&mut self) {
        if self
            .provider
            .explicit_provider_pin_for_current_model()
            .is_some()
        {
            self.session.model = Some(self.provider_model());
            self.session.provider_key = Some("openrouter".to_string());
            self.session.pin_route("openrouter".to_string());
        }
    }

    /// Get the short/friendly name for this session (e.g., "fox")
    pub fn session_short_name(&self) -> Option<&str> {
        self.session.short_name.as_deref()
    }
}

#[cfg(test)]
mod output_tail_tests {
    use super::*;

    fn message(role: &str, content: serde_json::Value) -> StoredMessage {
        serde_json::from_value(serde_json::json!({
            "id": "message", "role": role, "content": content,
        }))
        .unwrap()
    }

    #[test]
    fn automatic_output_tail_excludes_tools_and_private_content() {
        let messages = vec![
            message(
                "assistant",
                serde_json::json!([{"type":"text", "text":"previous turn"}]),
            ),
            message(
                "user",
                serde_json::json!([{"type":"text", "text":"private user input"}]),
            ),
            message(
                "assistant",
                serde_json::json!([
                    {"type":"reasoning", "text":"private reasoning must not leak"},
                    {"type":"reasoning_trace", "text":"private trace must not leak"},
                    {"type":"text", "text":"Implemented the parser fix."},
                    {"type":"tool_result", "tool_use_id":"prior", "content":"private result must not leak"},
                    {"type":"tool_use", "id":"test", "name":"bash", "input":{"intent":"Run parser tests"}}
                ]),
            ),
            message(
                "user",
                serde_json::json!([{"type":"text", "text":"tool stdout must not leak"}]),
            ),
            message("assistant", serde_json::json!([])),
        ];
        assert_eq!(
            assistant_output_tail_after(&messages, 1).as_deref(),
            Some("Implemented the parser fix.")
        );
        assert_eq!(assistant_output_tail_after(&messages, messages.len()), None);
        assert_eq!(assistant_output_tail_after(&messages, usize::MAX), None);
    }

    #[test]
    fn automatic_output_tail_uses_only_latest_nonempty_assistant_response() {
        let messages = vec![
            message(
                "assistant",
                serde_json::json!([{"type":"text", "text":"first commentary"}]),
            ),
            message(
                "assistant",
                serde_json::json!([
                    {"type":"text", "text":"final commentary"},
                    {"type":"text", "text":"second paragraph"}
                ]),
            ),
            message(
                "assistant",
                serde_json::json!([
                    {"type":"text", "text":" \n\t"},
                    {"type":"tool_use", "id":"test", "name":"bash", "input":{}}
                ]),
            ),
        ];
        assert_eq!(
            assistant_output_tail_after(&messages, 0).as_deref(),
            Some("final commentary\n\nsecond paragraph")
        );
        assert_eq!(assistant_output_tail_after(&messages, 2), None);
    }

    #[test]
    fn automatic_output_tail_preserves_utf8_when_truncating_latest_response() {
        let long = format!("{}\nLATEST RESULT", "界🦀".repeat(3000));
        let messages = [message(
            "assistant",
            serde_json::json!([{"type":"text", "text":long}]),
        )];
        let tail = assistant_output_tail_after(&messages, 0).unwrap();
        assert_eq!(
            tail.chars().count(),
            jcode_swarm_core::MAX_SWARM_COMPLETION_REPORT_CHARS
        );
        assert!(tail.starts_with("[Earlier response text truncated by jcode.]"));
        assert!(tail.ends_with("LATEST RESULT"));
    }
}
