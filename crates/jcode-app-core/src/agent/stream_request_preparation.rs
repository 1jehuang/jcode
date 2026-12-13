//! Provider transport prewarming and post-compaction request metadata.

use super::*;

/// Start of the hidden message that carries an agent definition's persona.
pub(crate) const PERSONA_PREFIX: &str = "<system-reminder>\n# Agent persona:";

impl Agent {
    /// ACP owns conversation state and tool execution. Only forward the latest
    /// visible user input, never harness reminders or a synthesized inference prompt.
    pub(in crate::agent) fn native_agent_messages(&mut self) -> Vec<Message> {
        if self.provider.name() == "serverless" {
            self.preflight_relay_context();
            // Send the active native history, including any restored summary.
            // The gateway reconciles this prefix with its own tool rounds.
            let (messages, _) = self.messages_for_provider();
            return if messages
                .last()
                .is_some_and(|message| message.role == Role::User)
            {
                messages
            } else {
                Vec::new()
            };
        }
        let visible = self.session.visible_conversation_messages();
        let Some((latest, history)) = visible.split_last() else {
            return Vec::new();
        };
        if latest.role != Role::User {
            return Vec::new();
        }
        let mut task = latest.to_message();
        if self.provider.name().eq_ignore_ascii_case("antigravity") {
            // The native session knows its own turns, not turns completed by a
            // different provider. Only bridge the immediately preceding stint.
            let snapshots = &self.session.env_snapshots;
            let last_other = snapshots
                .iter()
                .rposition(|s| !s.provider.eq_ignore_ascii_case("antigravity"));
            if let Some(last_other) = last_other
                && let Some(entered) = snapshots.get(last_other + 1)
                && !history.iter().any(|m| {
                    m.role == Role::Assistant
                        && m.timestamp.is_some_and(|t| t >= entered.captured_at)
                })
            {
                let left = snapshots[..last_other]
                    .iter()
                    .rposition(|s| s.provider.eq_ignore_ascii_case("antigravity"))
                    .map(|i| snapshots[i + 1].captured_at);
                let mut excerpts = Vec::new();
                let mut remaining = 8192;
                for message in history
                    .iter()
                    .rev()
                    .filter(|m| left.is_none_or(|left| m.timestamp.is_some_and(|t| t >= left)))
                {
                    for block in message.content.iter().rev() {
                        if let ContentBlock::Text { text, .. } = block
                            && !text.trim().is_empty()
                            && remaining > 0
                        {
                            let snippet: String = text.chars().take(remaining.min(2048)).collect();
                            remaining = remaining.saturating_sub(snippet.chars().count() + 16);
                            excerpts.push(format!("{:?}: {snippet}", message.role));
                        }
                    }
                    if remaining == 0 {
                        break;
                    }
                }
                if !excerpts.is_empty() {
                    excerpts.reverse();
                    let text = format!(
                        "Recent conversation before switching providers (background only):\n{}\nCurrent user task follows.",
                        excerpts.join("\n")
                    );
                    task.content.insert(
                        0,
                        ContentBlock::Text {
                            text,
                            cache_control: None,
                        },
                    );
                }
            }
        }
        // The native session never sees hidden messages, so an agent persona
        // would be dropped. Send it with the first task of the session; later
        // turns rely on the native session keeping it.
        let persona: Vec<ContentBlock> = if self
            .session
            .messages
            .iter()
            .any(|m| m.role == Role::Assistant)
        {
            Vec::new()
        } else {
            self.session
                .messages
                .iter()
                .filter(|m| {
                    m.role == Role::User
                        && m.display_role == Some(StoredDisplayRole::System)
                        && m.content.iter().any(|block| {
                            matches!(block, ContentBlock::Text { text, .. }
                                if text.starts_with(PERSONA_PREFIX))
                        })
                })
                .flat_map(|m| m.content.iter().cloned())
                .collect()
        };
        if !persona.is_empty() {
            task.content.splice(0..0, persona);
        }
        vec![task]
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
