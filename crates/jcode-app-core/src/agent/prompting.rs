//! Purpose: Build the Agent's system prompt and tool surface and project runtime skill, context and profile snapshots.
//! Invariants: Debug context never locks tools or consumes pending memory; the skills snapshot's generation observes only the global registry and never gates loading.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/agent/prompting.rs
//! ├── crates/jcode-app-core/src/agent.rs
//! ├── crates/jcode-app-core/src/agent/prompting_recovery_tests.rs
//! ├── crates/jcode-app-core/src/screen_context.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/sdk.rs
//! ├── crates/jcode-app-core/src/tool/skill_generation.rs
//! ├── crates/jcode-base/src/agent_profile.rs
//! ├── crates/jcode-base/src/instruction_sources.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/memory.rs
//! ├── crates/jcode-base/src/memory_agent.rs
//! ├── crates/jcode-base/src/message.rs
//! ├── crates/jcode-base/src/prompt.rs
//! ├── crates/jcode-base/src/skill.rs
//! ├── crates/jcode-protocol/src/lib.rs
//! ├── external: anyhow [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/agent/prompting.rs
//! ├── crates/jcode-app-core/src/agent.rs
//! └── crates/jcode-app-core/src/agent/prompting_recovery_tests.rs

use super::Agent;
use crate::logging;
use crate::message::{Message, ToolDefinition};

#[cfg(test)]
#[path = "prompting_recovery_tests.rs"]
mod recovery_tests;

impl Agent {
    /// Select a snapshotted profile without changing the full system prompt override.
    pub fn set_agent_profile(
        &mut self,
        profile: Option<crate::agent_profile::AgentProfile>,
    ) -> anyhow::Result<()> {
        let previous = std::mem::replace(&mut self.session.agent_profile, profile);
        let previous_provider_session_id = self.session.provider_session_id.take();
        if let Err(error) = self.session.save() {
            self.session.agent_profile = previous;
            self.session.provider_session_id = previous_provider_session_id;
            return Err(error);
        }
        // Native runtimes and response cursors may retain the old system text.
        // Commit first, then gate the next provider request on a full reset.
        self.provider_session_id = None;
        if !self.provider_conversation_reset_pending {
            self.preserve_compaction_on_provider_reset = true;
        }
        self.provider_conversation_reset_pending = true;
        self.locked_tools = None;
        self.cache_tracker.reset();
        self.kv_cache_monitor.reset();
        Ok(())
    }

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
        // Shadow observation only: the global registry, never this session's overlay.
        let host_tools = crate::tool::skill_generation::host_tools(&self.registry);
        let generation = match self.registry.skills().try_read() {
            Ok(global) => crate::tool::skill_generation::snapshot(&global, &host_tools),
            Err(_) => crate::tool::skill_generation::snapshot(&self.skills, &host_tools),
        };
        serde_json::json!({"skills": skills, "endorsed": endorsed,
            "active_skill": self.active_skill, "generation": generation})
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
        let effective_tools = self.locked_tools.as_ref().unwrap_or(&current_tools);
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
        let system_tokens = split.estimated_tokens();
        let tool_tokens = ToolDefinition::aggregate_prompt_token_estimate(tools);
        let prefix_tokens = system_tokens + tool_tokens;
        logging::info(&format!(
            "Prompt prefix estimate: total={} tokens (system={} tools={})",
            prefix_tokens, system_tokens, tool_tokens
        ));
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
        if let Some(profile) = &self.session.agent_profile {
            return self.build_profile_system_prompt_split(profile, memory_prompt);
        }
        let mut split = self.build_jcode_system_prompt_split(memory_prompt);
        if self.provider.uses_own_system_prompt() {
            // The provider brings its own prompt, tools and instruction files.
            // Send only where the session runs and its custom prompt.
            split.static_part = [
                self.session
                    .working_dir
                    .as_deref()
                    .map(crate::prompt::own_prompt_session_context),
                self.session.system_prompt.clone(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n\n");
        }
        split
    }

    fn build_profile_system_prompt_split(
        &self,
        profile: &crate::agent_profile::AgentProfile,
        memory_prompt: Option<&str>,
    ) -> crate::prompt::SplitSystemPrompt {
        use crate::instruction_sources::{InstructionSourceKind, formatted_content};
        let working_dir = self
            .session
            .working_dir
            .as_deref()
            .map(std::path::Path::new);
        let sources = &profile.instruction_sources;
        let mut split = crate::prompt::build_system_prompt_split_with_instruction_sources(
            &self.prompt_skills_snapshot,
            self.session.is_canary,
            memory_prompt,
            working_dir,
            sources,
        )
        .0;
        if self.provider.uses_own_system_prompt() {
            // These providers still manage their own native instruction files.
            // Only Jcode-controlled sources are governed by this allowlist.
            split.static_part = self
                .session
                .working_dir
                .as_deref()
                .map(crate::prompt::own_prompt_session_context)
                .unwrap_or_default();
            for kind in [
                InstructionSourceKind::AgentsMd,
                InstructionSourceKind::SystemPrompt,
                InstructionSourceKind::PromptOverlay,
                InstructionSourceKind::PreferredTools,
            ] {
                let content = if kind == InstructionSourceKind::SystemPrompt {
                    crate::instruction_sources::first_content(sources, kind).map(str::to_owned)
                } else {
                    formatted_content(sources, kind).0
                };
                if let Some(content) = content {
                    if !split.static_part.is_empty() {
                        split.static_part.push_str("\n\n");
                    }
                    split.static_part.push_str(&content);
                }
            }
        }
        // While profiled, the old full override is an optional additive source.
        // Turning the profile off restores its original full-override semantics.
        if let Some(content) =
            formatted_content(sources, InstructionSourceKind::SessionSystemPrompt).0
        {
            if !split.static_part.is_empty() {
                split.static_part.push_str("\n\n");
            }
            split.static_part.push_str(&content);
        }
        if !split.static_part.is_empty() {
            split.static_part.push_str("\n\n");
        }
        split.static_part.push_str(&profile.instructions);
        split
    }

    fn build_jcode_system_prompt_split(
        &self,
        memory_prompt: Option<&str>,
    ) -> crate::prompt::SplitSystemPrompt {
        if let Some(ref override_prompt) = self.session.system_prompt {
            let split = crate::prompt::SplitSystemPrompt {
                static_part: self.append_session_system_prompt(override_prompt.clone()),
                dynamic_part: crate::screen_context::dynamic_prompt(self.session_id()),
            };
            return split;
        }

        // The active skill is not rendered here: its body enters the
        // transcript once (`inject_active_skill`), so toggling a skill never
        // rewrites the system prompt.

        // Frozen per session so skill installs never rewrite the cached
        // system prefix. Later installs are announced in the transcript.
        let available_skills = &self.prompt_skills_snapshot;

        let working_dir = self
            .session
            .working_dir
            .as_ref()
            .map(std::path::PathBuf::from);

        let (mut split, _context_info) = crate::prompt::build_system_prompt_split_with_agents_md(
            None,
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
        if let Some(config) = crate::tool::sdk::config(self.session_id())
            && let Some(append) = &config.system_prompt_append
        {
            if !prompt.is_empty() {
                prompt.push_str("\n\n");
            }
            prompt.push_str(append);
            if self.is_jarvis_root(&config) {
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
