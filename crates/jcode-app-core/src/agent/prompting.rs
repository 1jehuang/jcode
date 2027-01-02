use super::Agent;
use crate::logging;
use crate::message::{Message, ToolDefinition};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PromptPrefixAccounting {
    pub total_tokens: usize,
    pub system_tokens: usize,
    pub tool_tokens: usize,
    pub deferred_tool_tokens: usize,
}

pub(super) fn prompt_prefix_accounting(
    split: &crate::prompt::SplitSystemPrompt,
    tools: &[ToolDefinition],
) -> PromptPrefixAccounting {
    let system_tokens = split.estimated_tokens();
    let (tool_tokens, deferred_tool_tokens) =
        tools
            .iter()
            .fold((0usize, 0usize), |(eager, deferred), tool| {
                let tokens = tool.prompt_token_estimate();
                if tool.defer_loading {
                    (eager, deferred + tokens)
                } else {
                    (eager + tokens, deferred)
                }
            });
    PromptPrefixAccounting {
        total_tokens: system_tokens + tool_tokens,
        system_tokens,
        tool_tokens,
        deferred_tool_tokens,
    }
}

impl Agent {
    pub(crate) fn runtime_skills_snapshot(&self) -> serde_json::Value {
        let registry = self.current_skills_snapshot();
        let mut loaded = registry.list();
        loaded.sort_by(|a, b| a.name.cmp(&b.name));
        let skills: Vec<_> = loaded
            .iter()
            .map(|skill| {
                serde_json::json!({
                    "name": skill.name, "description": skill.description,
                    "path": skill.path, "allowed_tools": skill.allowed_tools,
                })
            })
            .collect();
        let endorsed: Vec<_> = crate::skill::endorsed_skills().iter().map(|skill| serde_json::json!({
            "name": skill.name, "description": skill.description, "category": skill.category,
            "source": skill.source, "install": skill.install, "installed": registry.contains(skill.name),
        })).collect();
        serde_json::json!({"skills": skills, "endorsed": endorsed, "active_skill": self.active_skill})
    }

    pub(crate) fn runtime_agent_model_overrides(&self) -> serde_json::Value {
        serde_json::json!(self.session.agent_model_overrides)
    }

    pub(crate) async fn runtime_context_snapshot(&self) -> serde_json::Value {
        let mut context = self.debug_context().await;
        context["messages"] = serde_json::json!(self.session.visible_conversation_messages());
        context["context_window"] = serde_json::json!(self.provider_context_window());
        context
    }

    /// Explicitly prepare/freeze the same tool surface used by provider turns.
    /// Unlike `debug_context`, this may update the tool cache. It never calls a provider.
    pub async fn prepare_debug_context(&mut self) -> serde_json::Value {
        let prepared_tools = self.tool_definitions().await;
        let mut context = self.debug_context().await;
        context["prepared_tools"] = serde_json::json!(prepared_tools);
        context
    }

    /// Inspect the next request's static context without inference, prewarming,
    /// or locking a new tool snapshot. Pending memory is deliberately not consumed.
    pub async fn debug_context(&self) -> serde_json::Value {
        let prompt = self.build_system_prompt_split(None);
        let current_tools = self.tool_definitions_for_debug().await;
        let effective_tools = self.locked_tools.as_deref().unwrap_or(&current_tools);
        let locked_tool_names = self.locked_tools.as_ref().map(|tools| {
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>()
        });
        serde_json::json!({
            "session_id": self.session.id,
            "working_dir": self.session.working_dir,
            "mode": if self.is_desktop_selfdev() { "desktop" }
                else if self.session.is_canary { "cli" } else { "regular" },
            "is_canary": self.session.is_canary,
            "system_prompt": {
                "static": prompt.static_part,
                "dynamic": prompt.dynamic_part,
                "pending_memory_included": false,
            },
            "tools_locked": self.locked_tools.is_some(),
            "locked_tool_names": locked_tool_names,
            "effective_tools": effective_tools,
            "current_tools": current_tools,
        })
    }

    pub(super) fn log_prompt_prefix_accounting(
        &self,
        split: &crate::prompt::SplitSystemPrompt,
        tools: &[ToolDefinition],
    ) {
        let accounting = prompt_prefix_accounting(split, tools);
        if accounting.deferred_tool_tokens > 0 {
            logging::info(&format!(
                "Prompt prefix estimate: total={} tokens (system={} tools={} deferred_tools={})",
                accounting.total_tokens,
                accounting.system_tokens,
                accounting.tool_tokens,
                accounting.deferred_tool_tokens
            ));
        } else {
            logging::info(&format!(
                "Prompt prefix estimate: total={} tokens (system={} tools={})",
                accounting.total_tokens, accounting.system_tokens, accounting.tool_tokens
            ));
        }
    }

    pub(super) fn build_memory_prompt_nonblocking_shared(
        &self,
        messages: std::sync::Arc<[Message]>,
        _memory_event_tx: Option<crate::memory::MemoryEventSink>,
    ) -> Option<crate::memory::PendingMemory> {
        if !self.memory_enabled {
            return None;
        }

        let session_id = &self.session.id;

        let fresh_user_turn = crate::message::ends_with_fresh_user_turn(&messages);
        let pending = if fresh_user_turn {
            crate::memory::take_pending_memory_for_project(
                session_id,
                self.session.working_dir.as_deref(),
            )
        } else {
            None
        };

        // Use the persistent memory-agent pipeline as the single source of truth.
        // Running both this and the legacy MemoryManager background retrieval path
        // can prepare overlapping pending prompts for the same turn, which makes
        // memory injection feel overly aggressive.
        // Relevance results are consumed only at the start of a fresh user turn.
        // Enqueuing again after every tool result runs the local embedding model
        // for each provider continuation without creating an additional injection
        // opportunity. One update per user turn keeps memory current while avoiding
        // redundant 512-token inference during tool-heavy agent loops.
        if fresh_user_turn {
            crate::memory_agent::update_context_sync_with_dir(
                session_id,
                messages,
                self.session.working_dir.clone(),
            );
        }

        pending
    }

    /// Build split system prompt for better caching
    /// Returns static (cacheable) and dynamic (not cached) parts separately
    pub(super) fn build_system_prompt_split(
        &self,
        memory_prompt: Option<&str>,
    ) -> crate::prompt::SplitSystemPrompt {
        if let Some(ref override_prompt) = self.session.system_prompt {
            return crate::prompt::SplitSystemPrompt {
                static_part: self.append_session_system_prompt(override_prompt.clone()),
                dynamic_part: crate::screen_context::dynamic_prompt(self.session_id()),
            };
        }

        // The active skill prompt is announced once in the transcript when the
        // skill is activated (see `announce_active_skill`). Keeping it out of
        // the system prompt means switching skills never invalidates the cache.
        let skill_prompt: Option<String> = None;

        // Frozen per session so skill installs never rewrite the cached
        // system prefix. Later installs are announced in the transcript.
        let available_skills = &self.prompt_skills_snapshot;

        let working_dir = self
            .session
            .working_dir
            .as_ref()
            .map(std::path::PathBuf::from);

        let (mut split, _context_info) = crate::prompt::build_system_prompt_split_with_agents_md(
            skill_prompt.as_deref(),
            available_skills,
            self.session.is_canary,
            memory_prompt,
            working_dir.as_deref(),
            self.agents_md_snapshot.clone(),
        );

        split.static_part = self.append_session_system_prompt(split.static_part);
        split
            .dynamic_part
            .push_str(&crate::screen_context::dynamic_prompt(self.session_id()));
        split
    }

    pub(super) fn is_jarvis_root(&self, config: &crate::protocol::SessionToolConfig) -> bool {
        self.session.parent_id.is_none()
            && config.custom.iter().any(|tool| tool.name == "speak")
            && config
                .system_prompt_append
                .as_deref()
                .is_some_and(|p| p.lines().any(|line| line == "## Jarvis voice interaction"))
    }

    fn append_session_system_prompt(&self, mut prompt: String) -> String {
        // The gateway may grant sandbox access for just this turn. Do not
        // persist these instructions in the session or send them to children.
        if crate::tool::remote_exec::sandbox::native_recovery(self.session_id()) {
            prompt.push_str("\n\n## Execution environment\n\nKeep the active workspace. If it goes offline, continue without tools when possible. Never replay a dispatched tool with an unknown outcome. ");
            prompt.push_str(crate::tool::remote_exec::sandbox::DEVICE_RECOVERY);
        }
        let (append, jarvis) = if let Some(mode) = self.hosted_jarvis {
            (Some(crate::jarvis_voice::prompt(mode)), true)
        } else if let Some(config) = crate::tool::sdk::config(self.session_id()) {
            let jarvis = self.is_jarvis_root(&config);
            (config.system_prompt_append, jarvis)
        } else {
            return prompt;
        };
        if let Some(append) = append {
            if !prompt.is_empty() {
                prompt.push_str("\n\n");
            }
            prompt.push_str(&append);
            if jarvis {
                prompt.push_str("\n\n");
                prompt.push_str(include_str!("jarvis_coordinator.md").trim());
            }
        }
        prompt
    }

    /// Non-blocking memory prompt - takes pending result and spawns check for next turn
    #[cfg(test)]
    pub(super) fn build_memory_prompt_nonblocking(
        &self,
        messages: &[Message],
        _memory_event_tx: Option<crate::memory::MemoryEventSink>,
    ) -> Option<crate::memory::PendingMemory> {
        self.build_memory_prompt_nonblocking_shared(messages.to_vec().into(), _memory_event_tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::SplitSystemPrompt;

    fn tool(name: &str, description: &str, deferred: bool) -> ToolDefinition {
        let tool = ToolDefinition::new(name, description, serde_json::json!({"type": "object"}));
        if deferred { tool.deferred() } else { tool }
    }

    #[test]
    fn prompt_prefix_accounting_excludes_deferred_tool_payloads() {
        let split = SplitSystemPrompt {
            static_part: "s".repeat(40),
            dynamic_part: String::new(),
        };
        let eager = tool("eager", &"d".repeat(400), false);
        let deferred = tool("deferred", &"d".repeat(4000), true);

        let accounting = prompt_prefix_accounting(&split, &[eager.clone(), deferred.clone()]);

        assert_eq!(accounting.system_tokens, split.estimated_tokens());
        assert_eq!(accounting.tool_tokens, eager.prompt_token_estimate());
        assert_eq!(
            accounting.deferred_tool_tokens,
            deferred.prompt_token_estimate()
        );
        assert_eq!(
            accounting.total_tokens,
            accounting.system_tokens + accounting.tool_tokens
        );
        assert!(
            accounting.total_tokens
                < accounting.system_tokens
                    + eager.prompt_token_estimate()
                    + deferred.prompt_token_estimate()
        );
    }

    #[test]
    fn prompt_prefix_accounting_matches_eager_only_tools() {
        let split = SplitSystemPrompt {
            static_part: "system".to_string(),
            dynamic_part: "dynamic".to_string(),
        };
        let tools = vec![
            tool("one", &"d".repeat(200), false),
            tool("two", &"d".repeat(600), false),
        ];

        let accounting = prompt_prefix_accounting(&split, &tools);

        assert_eq!(
            accounting.tool_tokens,
            ToolDefinition::aggregate_prompt_token_estimate(&tools)
        );
        assert_eq!(accounting.deferred_tool_tokens, 0);
        assert_eq!(
            accounting.total_tokens,
            split.estimated_tokens() + accounting.tool_tokens
        );
    }
}
