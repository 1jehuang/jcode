use super::*;
use crate::protocol::UsagePricingStatus;

impl TokenUsage {
    pub(crate) fn debug_json(&self) -> serde_json::Value {
        serde_json::json!({
            "input": self.input_tokens, "output": self.output_tokens,
            "cache_read": self.cache_read_input_tokens, "cache_write": self.cache_creation_input_tokens,
            "prompt_tokens": self.prompt_tokens, "pricing": self.pricing,
        })
    }
}

/// One provider attempt, not a whole turn. A terminal receipt can arrive on
/// either side of the counters, so only assess coverage when taking a snapshot.
pub(super) struct AttemptUsage {
    mobile: Option<MobileReceipts>,
    provider: String,
    requested_model: String,
    pub(super) mirror: bool,
    counters: jcode_provider_core::SimpleCompletionUsage,
    pub(super) prompt_tokens: Option<u64>,
    receipt: Option<UsagePricingStatus>,
}

impl AttemptUsage {
    pub(super) fn for_agent(agent: &Agent) -> Self {
        let provider = agent.provider.as_ref();
        let mobile = agent.mobile_receipts.get().cloned();
        if let Some(receipts) = &mobile {
            receipts.clear_model();
        }
        Self {
            mobile,
            provider: provider.name().to_owned(),
            requested_model: provider.model(),
            mirror: provider.relays_remote_agent_activity(),
            counters: Default::default(),
            prompt_tokens: None,
            receipt: None,
        }
    }

    pub(super) fn rollback(&mut self) {
        if let Some(receipts) = &self.mobile {
            receipts.clear_model();
        }
        self.counters = Default::default();
        self.prompt_tokens = None;
        self.receipt = None;
    }

    pub(super) fn observe_mobile_model(
        &self,
        model: &str,
        auth: Option<jcode_provider_core::ServingAuth>,
    ) {
        // A relay's own serving state also handles account switches and
        // handoffs. Never revive a stale progress model from a local copy.
        if !self.mirror
            && let Some(receipts) = &self.mobile
        {
            receipts.observe_model(&self.provider, &self.requested_model, model, auth);
        }
    }

    pub(super) fn observe(
        &mut self,
        recorder: &mut super::streaming::StreamUsageRecorder,
        input: Option<u64>,
        output: Option<u64>,
        read: Option<u64>,
        write: Option<u64>,
    ) -> bool {
        if !self.counters.observe_cumulative(input, output, read, write) {
            return false;
        }
        let provider = &self.provider;
        // A hosted client's mirror isn't another provider response. The
        // gateway agent already observes each underlying attempt separately.
        if !self.mirror {
            recorder.observe(
                provider,
                &self.requested_model,
                self.counters(),
                self.counters.input_includes_cache,
            );
        }
        self.prompt_tokens = self
            .counters
            .prompt(provider)
            .and_then(|p| p.checked_tokens());
        true
    }

    pub(super) fn observe_layout(&mut self, inclusive: bool) {
        self.counters.input_includes_cache.get_or_insert(inclusive);
    }

    pub(super) fn reusable_tokens(&self) -> u64 {
        if let Some(prompt) = self.counters.prompt(&self.provider) {
            prompt.reusable()
        } else {
            self.counters
                .cache_read_input_tokens
                .unwrap_or(0)
                .saturating_add(self.counters.cache_creation_input_tokens.unwrap_or(0))
        }
    }

    pub(super) fn counters(&self) -> [Option<u64>; 4] {
        self.counters.counters()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.counters.is_empty()
    }

    pub(super) fn has_output(&self) -> bool {
        self.counters.output_tokens.is_some()
    }

    pub(super) fn observe_cost(&mut self, nanos: Option<u64>) {
        self.receipt = Some(UsagePricingStatus::observe_receipt(self.receipt, nanos));
    }

    pub(super) fn pricing(&self) -> Option<UsagePricingStatus> {
        if self.prompt_tokens.is_none() || !self.has_output() {
            Some(UsagePricingStatus::Partial)
        } else {
            self.receipt
        }
    }

    /// Keep legacy numeric counters for CLI/debug clients. Partial marks
    /// placeholders even if this request never emitted a token event.
    pub(super) fn snapshot(&self) -> TokenUsage {
        let [input, output, read, write] = self.counters();
        TokenUsage {
            input_tokens: input.unwrap_or(0),
            output_tokens: output.unwrap_or(0),
            cache_read_input_tokens: read,
            cache_creation_input_tokens: write,
            prompt_tokens: self.prompt_tokens,
            pricing: self.pricing(),
        }
    }

    pub(super) fn counter_labels(&self) -> [String; 4] {
        self.counters()
            .map(|n| n.map_or_else(|| "unknown".to_string(), |n| n.to_string()))
    }

    pub(super) fn token_summary(&self) -> String {
        let [input, output, read, write] = self.counter_labels();
        let mut summary = format!("[Tokens] upload: {input} download: {output}");
        if self.counters.cache_read_input_tokens.is_some()
            || self.counters.cache_creation_input_tokens.is_some()
        {
            summary.push_str(&format!(" cache_read: {read} cache_write: {write}"));
        }
        if self.pricing() == Some(UsagePricingStatus::Partial) {
            summary.push_str(" (partial)");
        }
        summary
    }
}

impl Agent {
    /// Keep native counters for session statistics and count each cache token
    /// only once in the context gauge and total, including on delegated calls.
    pub(super) async fn record_attempt_metrics(&self, usage: &AttemptUsage) {
        if let Some(receipts) = &usage.mobile {
            let nanos = match usage.pricing() {
                Some(UsagePricingStatus::Metered { nanos }) => Some(nanos),
                _ => None,
            };
            receipts.record(nanos, usage.mirror);
        }
        if usage.mirror {
            crate::telemetry::ProviderUsage::from(usage.counters()).record_mirrored_session();
        } else if usage.is_empty() {
            // The stream recorder sees only measured attempts. A successful
            // silent call still invalidates the turn and session aggregates.
            crate::telemetry::ProviderUsage::record_observation(
                &usage.provider,
                usage.counters(),
                None,
            );
        }
        crate::session_metrics::record_token_usage(
            &self.session.id,
            usage.prompt_tokens,
            usage.counters.output_tokens,
            usage.mirror,
        );
        // A stream may emit many cumulative reports or roll back. Sample once
        // after validation, keeping legacy estimates out of measured sidecars.
        self.update_compaction_usage_from_stream(
            usage.counters.prompt(&usage.provider).map(|p| p.context()),
        )
        .await;
        if let Some(context) = usage.prompt_tokens {
            crate::session_telemetry::save_context(
                &self.session,
                context,
                Some(self.effective_context_budget().await),
                &usage.provider,
                self.provider.active_resolved_credential(),
                self.provider.serving_oauth_account_label(),
            );
        } else {
            crate::session_telemetry::clear_context(&self.session.id);
        }
    }

    /// Called by the continuation owner, not by individual model retries.
    pub fn start_auto_poke_tracking(&mut self, automatic: bool) {
        if automatic {
            self.auto_poke_guard.begin(&self.session.messages);
        } else {
            self.auto_poke_guard = Default::default();
        }
    }

    pub fn auto_poke_stopped(&mut self) -> bool {
        self.auto_poke_guard.stopped(&self.session.messages)
    }

    /// Keep failed turns visible after reconnect without adding diagnostic text
    /// to the provider's conversation context.
    pub(crate) fn persist_turn_error(&mut self, message: &str) -> anyhow::Result<()> {
        self.session
            .record_replay_display_message("error", None, message);
        self.persist_session_now()
    }

    pub(crate) fn add_message(
        &mut self,
        role: Role,
        content: impl Into<crate::message::SharedContent>,
    ) -> String {
        let id = self.session.add_message(role, content);
        let compaction = self.registry.compaction();
        if let Ok(mut manager) = compaction.try_write() {
            if let Some(message) = self.session.messages.last() {
                manager.notify_message_added_blocks(&message.content);
            } else {
                manager.notify_message_added();
            }
        }
        id
    }

    pub(crate) fn add_message_with_display_role(
        &mut self,
        role: Role,
        content: impl Into<crate::message::SharedContent>,
        display_role: Option<StoredDisplayRole>,
    ) -> String {
        let id = self
            .session
            .add_message_with_display_role(role, content, display_role);
        let compaction = self.registry.compaction();
        if let Ok(mut manager) = compaction.try_write() {
            if let Some(message) = self.session.messages.last() {
                manager.notify_message_added_blocks(&message.content);
            } else {
                manager.notify_message_added();
            }
        }
        id
    }

    pub(crate) fn add_message_with_duration(
        &mut self,
        role: Role,
        content: impl Into<crate::message::SharedContent>,
        duration_ms: Option<u64>,
    ) -> String {
        let id = self
            .session
            .add_message_with_duration(role, content, duration_ms);
        let compaction = self.registry.compaction();
        if let Ok(mut manager) = compaction.try_write() {
            if let Some(message) = self.session.messages.last() {
                manager.notify_message_added_blocks(&message.content);
            } else {
                manager.notify_message_added();
            }
        }
        id
    }

    /// Persist only the final attempt's reported counters, never the numeric
    /// placeholders used for backwards-compatible debug snapshots.
    pub(super) fn stored_token_usage(
        &self,
        usage: &AttemptUsage,
        elapsed: Duration,
    ) -> Option<crate::session::StoredTokenUsage> {
        crate::session::stored_token_usage(
            &usage.counters,
            usage.prompt_tokens,
            elapsed,
            usage.pricing(),
            usage.mirror,
        )
    }

    pub(crate) fn add_message_ext(
        &mut self,
        role: Role,
        content: impl Into<crate::message::SharedContent>,
        duration_ms: Option<u64>,
        token_usage: Option<crate::session::StoredTokenUsage>,
    ) -> String {
        let id = self
            .session
            .add_message_ext(role, content, duration_ms, token_usage);
        let compaction = self.registry.compaction();
        if let Ok(mut manager) = compaction.try_write() {
            if let Some(message) = self.session.messages.last() {
                manager.notify_message_added_blocks(&message.content);
            } else {
                manager.notify_message_added();
            }
        }
        id
    }
}

impl Agent {
    /// Export the full conversation as a markdown transcript.
    pub fn export_conversation_markdown(&self) -> String {
        let mut md = String::new();
        for msg in &self.session.messages {
            let role_label = match msg.role {
                Role::User => "User",
                Role::Assistant => "Assistant",
            };
            md.push_str(&format!("### {}\n\n", role_label));
            for block in &msg.content {
                match block {
                    ContentBlock::Text { text, .. } => {
                        md.push_str(text);
                        md.push_str("\n\n");
                    }
                    ContentBlock::Reasoning { text } => {
                        md.push_str(&format!("*Thinking:* {}\n\n", text));
                    }
                    ContentBlock::ReasoningTrace { text } => {
                        md.push_str(&format!("*Thinking:* {}\n\n", text));
                    }
                    ContentBlock::AnthropicThinking { thinking, .. } => {
                        md.push_str(&format!("*Thinking:* {}\n\n", thinking));
                    }
                    ContentBlock::OpenAIReasoning { summary, .. } => {
                        if !summary.is_empty() {
                            md.push_str(&format!("*Thinking:* {}\n\n", summary.join("\n")));
                        }
                    }
                    ContentBlock::ToolUse { name, input, .. } => {
                        let input_str = serde_json::to_string_pretty(input)
                            .unwrap_or_else(|_| input.to_string());
                        md.push_str(&format!(
                            "**Tool: `{}`**\n```json\n{}\n```\n\n",
                            name, input_str
                        ));
                    }
                    ContentBlock::ToolResult {
                        content, is_error, ..
                    } => {
                        let label = if is_error == &Some(true) {
                            "Error"
                        } else {
                            "Result"
                        };
                        // Truncate very long results
                        let display = if content.len() > 2000 {
                            format!(
                                "{}... (truncated, {} chars total)",
                                crate::util::truncate_str(content, 2000),
                                content.len()
                            )
                        } else {
                            content.clone()
                        };
                        md.push_str(&format!("**{}:**\n```\n{}\n```\n\n", label, display));
                    }
                    ContentBlock::Image { .. } => {
                        md.push_str("[Image]\n\n");
                    }
                    ContentBlock::Video { .. } => {
                        md.push_str("[Video]\n\n");
                    }
                    ContentBlock::OpenAICompaction { .. } => {
                        md.push_str("[OpenAI native compaction]\n\n");
                    }
                    ContentBlock::ToolReference { .. } | ContentBlock::ProviderNative { .. } => {}
                }
            }
        }
        md
    }
}

impl Agent {
    pub(super) fn messages_end_with_tool_result(messages: &[Message]) -> bool {
        messages.iter().rev().any(|message| {
            if !matches!(message.role, Role::User) {
                return false;
            }
            if message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolResult { .. }))
            {
                return true;
            }
            message.content.iter().any(|block| match block {
                ContentBlock::Text { text, .. } => {
                    let trimmed = text.trim();
                    trimmed.starts_with("<system-reminder>")
                        // The empty-post-tool continuation is itself a
                        // User-role `<system-reminder>`. Counting it would let the
                        // injected instruction keep this predicate true on its own,
                        // so every later whitespace-only response appends another
                        // continuation and spends another call, with no tool result
                        // anywhere near.
                        && !trimmed.starts_with(
                            Self::EMPTY_POST_TOOL_CONTINUATION_PREFIX
                        )
                }
                _ => false,
            })
        })
    }
}

#[cfg(test)]
mod durable_error_tests {
    use super::*;

    struct NoNetworkProvider;

    #[async_trait::async_trait]
    impl crate::provider::Provider for NoNetworkProvider {
        async fn complete(
            &self,
            _: &[crate::message::Message],
            _: &[crate::message::ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<crate::provider::EventStream> {
            anyhow::bail!("test must not call provider")
        }

        fn name(&self) -> &str {
            "mock"
        }

        fn fork(&self) -> Arc<dyn crate::provider::Provider> {
            Arc::new(Self)
        }
    }

    #[test]
    fn message_insertion_retains_shared_payload_storage() {
        let _lock = crate::storage::lock_test_env();
        let mut agent = Agent::new_provisional_with_initial_working_dir(
            Arc::new(NoNetworkProvider),
            Registry::empty(),
            None,
        );
        let message = Message::user("shared payload");
        agent.add_message(Role::User, message.content.clone());
        assert!(
            agent
                .session
                .messages
                .last()
                .unwrap()
                .content
                .shares_storage_with(&message.content)
        );
    }

    #[test]
    fn failed_wake_error_is_saved_without_an_assistant_message() {
        let _lock = crate::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        struct RestoreHome(Option<std::ffi::OsString>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => crate::env::set_var("JCODE_HOME", value),
                    None => crate::env::remove_var("JCODE_HOME"),
                }
            }
        }
        let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
        crate::env::set_var("JCODE_HOME", home.path());
        let mut agent = Agent::new(Arc::new(NoNetworkProvider), Registry::empty());
        agent.add_message_with_display_role(
            Role::User,
            vec![ContentBlock::Text {
                text: "wake".into(),
                cache_control: None,
            }],
            Some(StoredDisplayRole::System),
        );
        let error = anyhow::anyhow!("invalid_request_error: missing call_id")
            .context("provider rejected wake");
        let message = crate::util::format_error_chain(&error);
        let message_count = agent.session.messages.len();
        let provider_messages = serde_json::to_value(&agent.session.messages).unwrap();
        agent.persist_turn_error(&message).unwrap();
        let loaded = Session::load(agent.session_id()).unwrap();
        assert_eq!(loaded.messages.len(), message_count);
        assert_eq!(agent.session.messages.len(), message_count);
        assert_eq!(
            serde_json::to_value(&loaded.messages).unwrap(),
            provider_messages
        );
        let history = crate::session::render_messages(&loaded);
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].content, "wake");
        assert_eq!(history[1].role, "error");
        assert_eq!(history[1].content, message);
        assert!(
            history[1]
                .content
                .contains("invalid_request_error: missing call_id")
        );
    }
}
