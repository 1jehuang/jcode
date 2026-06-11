use super::Agent;
use crate::logging;
use crate::message::{Message, ToolDefinition};

impl Agent {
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

        let pending = if crate::message::ends_with_fresh_user_turn(&messages) {
            crate::memory::take_pending_memory(session_id)
        } else {
            None
        };

        // Use the persistent memory-agent pipeline as the single source of truth.
        // Running both this and the legacy MemoryManager background retrieval path
        // can prepare overlapping pending prompts for the same turn, which makes
        // memory injection feel overly aggressive.
        crate::memory_agent::update_context_sync_with_dir(
            session_id,
            messages,
            self.session.working_dir.clone(),
        );

        pending
    }

    fn append_current_turn_system_reminder(&self, split: &mut crate::prompt::SplitSystemPrompt) {
        let Some(reminder) = self
            .current_turn_system_reminder
            .as_ref()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        else {
            return;
        };

        if !split.dynamic_part.is_empty() {
            split.dynamic_part.push_str("\n\n");
        }
        split.dynamic_part.push_str("# System Reminder\n\n");
        split.dynamic_part.push_str(reminder);
    }

    /// Build split system prompt for better caching
    /// Returns static (cacheable) and dynamic (not cached) parts separately
    pub(super) fn build_system_prompt_split(
        &self,
        memory_prompt: Option<&str>,
    ) -> crate::prompt::SplitSystemPrompt {
        if let Some(ref override_prompt) = self.system_prompt_override {
            return crate::prompt::SplitSystemPrompt {
                static_part: override_prompt.clone(),
                dynamic_part: String::new(),
            };
        }

        let skills = self.current_skills_snapshot();
        let skill_prompt = self
            .active_skill
            .as_ref()
            .and_then(|name| skills.get(name).map(|skill| skill.get_prompt().to_string()));

        let available_skills: Vec<crate::prompt::SkillInfo> = self
            .current_skills_snapshot()
            .list()
            .iter()
            .map(|skill| crate::prompt::SkillInfo {
                name: skill.name.clone(),
                description: skill.description.clone(),
            })
            .collect();

        let working_dir = self
            .session
            .working_dir
            .as_ref()
            .map(std::path::PathBuf::from);

        let (mut split, _context_info) = crate::prompt::build_system_prompt_split(
            skill_prompt.as_deref(),
            &available_skills,
            self.session.is_canary,
            memory_prompt,
            working_dir.as_deref(),
        );

        self.append_current_turn_system_reminder(&mut split);

        // 代码库感知: 注入当前工作区代码索引摘要 (tantivy)
        if let Ok(codebase_ctx) = crate::agent::prompting::codebase_context(&self.workspace) {
            if !codebase_ctx.is_empty() {
                split.dynamic_part.push_str(&format!(
                    "\n\n## 代码库上下文\n{}\n", codebase_ctx
                ));
            }
        }

        // Token 优化: 注入 Caveman 模式 (节省 ~30% 回复 token)
        split.static_part.push_str(crate::token_optimizer_wiring::caveman_suffix());

        // 性能模式状态: 注入 14-pattern 监控信息 (Claude/DeepSeek/Crush)
        if let Some(suite) = crate::perf_registry::perf_suite() {
            split.static_part.push_str(&crate::perf_registry::perf_system_prompt_suffix(&suite));
        }

        split
    }

    /// Non-blocking memory prompt - takes pending result and spawns check for next turn
    pub(super) fn build_memory_prompt_nonblocking(
        &self,
        messages: &[Message],
        _memory_event_tx: Option<crate::memory::MemoryEventSink>,
    ) -> Option<crate::memory::PendingMemory> {
        self.build_memory_prompt_nonblocking_shared(messages.to_vec().into(), _memory_event_tx)
    }
}

/// 代码库感知 — 提取项目结构和模块摘要注入 Agent 上下文
pub fn codebase_context(
    workspace: &crate::workspace_manager::WorkspaceManager,
) -> Result<String, String> {
    let root = workspace.root();
    let mut ctx = Vec::new();

    for manifest in &["Cargo.toml", "package.json", "CMakeLists.txt"] {
        let path = root.join(manifest);
        if path.exists() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                let preview: String = content.lines().take(30).collect::<Vec<_>>().join("\n");
                ctx.push(format!("### {}\n```\n{}\n```", manifest, preview));
                break;
            }
        }
    }

    if let Ok(entries) = std::fs::read_dir(root) {
        let dirs: Vec<String> = entries
            .filter_map(|e| e.ok()).filter(|e| e.path().is_dir())
            .filter(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                !n.starts_with('.') && n != "target" && n != "node_modules"
            })
            .map(|e| e.file_name().to_string_lossy().to_string())
            .take(20).collect();
        if !dirs.is_empty() {
            ctx.push(format!("目录: {}", dirs.join(", ")));
        }
    }

    if ctx.is_empty() { return Ok(String::new()); }
    Ok(ctx.join("\n"))
}
