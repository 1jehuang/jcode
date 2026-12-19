use super::*;
use crate::protocol::UsagePricingStatus;

/// One provider attempt, not a whole turn. A terminal receipt can arrive on
/// either side of the counters, so only assess coverage when taking a snapshot.
#[derive(Default)]
pub(super) struct AttemptUsage {
    counters: jcode_provider_core::SimpleCompletionUsage,
    receipt: Option<UsagePricingStatus>,
}

impl AttemptUsage {
    pub(super) fn observe(
        &mut self,
        agent: &mut Agent,
        recorder: &mut super::streaming::StreamUsageRecorder,
        input: Option<u64>,
        output: Option<u64>,
        read: Option<u64>,
        write: Option<u64>,
    ) -> bool {
        if !self.counters.observe_cumulative(input, output, read, write) {
            return false;
        }
        let counts = self.counters();
        recorder.observe(agent.provider.name(), &agent.provider.model(), counts);
        if let [Some(input), _, read, write] = counts {
            agent.update_compaction_usage_from_stream(input, read, write);
        }
        true
    }

    pub(super) fn counters(&self) -> [Option<u64>; 4] {
        [
            self.counters.input_tokens,
            self.counters.output_tokens,
            self.counters.cache_read_input_tokens,
            self.counters.cache_creation_input_tokens,
        ]
    }

    pub(super) fn is_empty(&self) -> bool {
        self.counters.is_empty()
    }

    pub(super) fn has_output(&self) -> bool {
        self.counters.output_tokens.is_some()
    }

    pub(super) fn observe_cost(&mut self, nanos: Option<u64>) {
        // Multiple upstream completions (e.g. video continuations) cannot be
        // reconciled with one set of cumulative counters. Never sum or reprice.
        self.receipt = Some(match (self.receipt, nanos) {
            (Some(_), _) => UsagePricingStatus::Partial,
            (None, Some(nanos)) => UsagePricingStatus::Metered { nanos },
            (None, None) => UsagePricingStatus::Unpriced,
        });
    }

    pub(super) fn pricing(&self) -> Option<UsagePricingStatus> {
        if self.counters.input_tokens.is_none() || !self.has_output() {
            Some(UsagePricingStatus::Partial)
        } else {
            self.receipt
        }
    }
}

impl Agent {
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

    /// Persist only the final attempt's reported counters. `last_usage` is a
    /// debug snapshot that cannot distinguish missing counts from real zeros.
    pub(super) fn stored_token_usage(
        &self,
        usage: &AttemptUsage,
        elapsed: Duration,
    ) -> Option<crate::session::StoredTokenUsage> {
        if usage.is_empty() {
            return None;
        }
        let [
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        ] = usage.counters();
        let pricing = usage.pricing();
        let elapsed_ms = elapsed.as_millis();
        Some(crate::session::StoredTokenUsage {
            prompt_tokens: input_tokens.map(|input| {
                self.effective_context_tokens_from_usage(
                    input,
                    cache_read_input_tokens,
                    cache_creation_input_tokens,
                )
            }),
            input_tokens: input_tokens.unwrap_or(0),
            output_tokens: output_tokens.unwrap_or(0),
            cache_read_input_tokens,
            cache_creation_input_tokens,
            request_elapsed_ms: (elapsed_ms <= u128::from(u64::MAX)).then_some(elapsed_ms as u64),
            partial: pricing == Some(UsagePricingStatus::Partial),
            metered_cost_nanos: match pricing {
                Some(UsagePricingStatus::Metered { nanos }) => Some(nanos),
                _ => None,
            },
        })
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
