//! Provider transport prewarming and post-compaction request metadata.

use super::*;

impl Agent {
    /// ACP owns conversation state and tool execution. Only forward the latest
    /// visible user input, never harness reminders or a synthesized inference prompt.
    pub(in crate::agent) fn native_agent_messages(&self) -> Vec<Message> {
        if self.provider.name() == "serverless" {
            // Unlike ACP, the stateless HTTP relay must send the full native
            // transcript. The gateway reconciles this view with its own tool
            // rounds, which the relay did not receive in the text reply.
            let messages = self.session.messages_for_provider_uncached();
            return if messages
                .last()
                .is_some_and(|message| message.role == Role::User)
            {
                messages
            } else {
                Vec::new()
            };
        }
        let latest = self
            .session
            .visible_conversation_messages()
            .into_iter()
            .last()
            .filter(|message| message.role == Role::User);
        match latest {
            Some(message) => vec![message.to_message()],
            None => Vec::new(),
        }
    }

    pub(in crate::agent) fn native_agent_system_prompt(&self) -> crate::prompt::SplitSystemPrompt {
        crate::prompt::SplitSystemPrompt {
            // The gateway builds its own default tool/runtime instructions.
            // Only an explicit saved override should replace those defaults.
            static_part: if self.provider.name() == "serverless" {
                self.session
                    .system_prompt
                    .as_deref()
                    .unwrap_or("")
                    .to_owned()
            } else {
                String::new()
            },
            dynamic_part: String::new(),
        }
    }

    pub(in crate::agent) fn bind_provider_workspace(&self) {
        if let Some(dir) = self.working_dir() {
            self.provider.set_working_dir(std::path::Path::new(dir));
        } else if let Ok(dir) = std::env::current_dir() {
            self.provider.set_working_dir(&dir);
        }
    }

    pub(super) async fn prepare_stream_request(
        &mut self,
        event_tx: &crate::stream_batching::BatchingSender,
    ) -> (
        Vec<ToolDefinition>,
        crate::prompt::SplitSystemPrompt,
        Vec<Message>,
    ) {
        self.bind_provider_workspace();
        if self.provider.owns_agent_loop() {
            return (
                Vec::new(),
                self.native_agent_system_prompt(),
                self.native_agent_messages(),
            );
        }
        // Start provider transport setup before deriving and potentially
        // compacting the request history. This is the first point where the
        // stable request settings are available.
        let mut tools = self.tool_definitions().await;
        let mut split_prompt = self.build_system_prompt_split(None);
        self.provider
            .prewarm(&tools, &split_prompt.static_part)
            .await;
        let (messages, compaction_event) = self.messages_for_provider();
        if let Some(event) = compaction_event {
            // Reset cache tracker and tool lock on compaction since the message history changes
            self.cache_tracker.reset();
            self.kv_cache_monitor.reset();
            self.locked_tools = None;
            logging::info(&format!(
                "Context compacted ({}{})",
                event.trigger,
                event
                    .pre_tokens
                    .map(|t| format!(" {} tokens", t))
                    .unwrap_or_default()
            ));
            let _ = event_tx.send(ServerEvent::Compaction {
                trigger: event.trigger.clone(),
                pre_tokens: event.pre_tokens,
                post_tokens: event.post_tokens,
                tokens_saved: event.tokens_saved,
                duration_ms: event.duration_ms,
                messages_dropped: event.messages_dropped,
                messages_compacted: event.messages_compacted,
                summary_chars: event.summary_chars,
                active_messages: event.active_messages,
            });
            // Compaction clears the tool lock, so rebuild the foreground
            // request metadata rather than relying on the pre-compaction snapshot.
            tools = self.tool_definitions().await;
            split_prompt = self.build_system_prompt_split(None);
        }

        (tools, split_prompt, messages)
    }
}
