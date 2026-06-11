mod agentgrep;
pub mod ambient;
mod apply_patch;
mod bash;
mod batch;
mod batch_edit;
mod code_intel;
pub mod debug_evaluate;
mod bg;

// Claude Code 借鉴模块：工具生命周期、提示词、diff编辑
pub mod lifecycle;
pub mod prompts;
pub mod diff_edit;
pub mod tool_macros;
pub mod batch_tools;
pub mod code_intel_tools;   // Deep tree-sitter: dead_code, complexity, duplicates, SOLID, smells
pub mod phase1_tools;
pub mod phase2_tools;
pub mod phase3_tools;
pub mod phase4_tools;
pub mod phase5_tools;
pub mod phase6_tools;
mod browser;

/// 一键注册全部 192 个工具到 Registry (188 CarpAI + 4 Sirchmunk)
pub fn register_all_tools(registry: &mut crate::tool::Registry) {
    batch_tools::register_batch_tools(registry);
    phase1_tools::register_phase1(registry);
    phase2_tools::register_phase2(registry);
    phase3_tools::register_phase3(registry);
    phase4_tools::register_phase4(registry);
    phase5_tools::register_phase5(registry);
    phase6_tools::register_phase6(registry);

    // 🔍 Sirchmunk: embedding-free realtime codebase search (3 tools)
    carpai_sirchmunk::register_tools(registry);

    tracing::info!("All 191 tools registered: CarpAI(188) + Sirchmunk(3)");
}
mod codesearch;
mod communicate;
mod conversation_search;
mod debug_socket;
mod edit;
mod glob;
mod gmail;
mod goal;
mod grep;
mod invalid;
mod ls;
mod lsp;
pub mod mcp;
mod memory;
mod multiedit;
mod open;
pub mod plan_mode;
mod open_design;
mod meep_sim;
mod kicad;
mod kicad_copilot;
mod ngspice;
mod sprint_planner;
mod patch;
mod read;
mod review;
pub mod selfdev;
mod session_search;
mod side_panel;
mod skill;
mod task;
mod todo;
mod webfetch;
mod websearch;
mod write;

use crate::compaction::CompactionManager;
use crate::provider::Provider;
use crate::skill::SkillRegistry;
use anyhow::Result;
use std::sync::Arc;
use tracing::info;

/// Audit log helper for tool executions
pub async fn record_tool_audit(
    audit_logger: &Option<Arc<crate::mcp::AuditLogger>>,
    user_id: Option<String>,
    session_id: Option<String>,
    tool_name: String,
    params: Option<serde_json::Value>,
    success: bool,
    error_message: Option<String>,
    duration_ms: u64,
) {
    if let Some(logger) = audit_logger {
        if let Err(e) = logger.record_invocation(
            user_id,
            session_id,
            tool_name,
            params,
            None, // result will be recorded separately
            success,
            error_message,
            duration_ms,
        ).await {
            tracing::warn!("Failed to record tool audit: {}", e);
        }
    }
}
use carpai_lock_manager::Shared;
use carpai_message_types::ToolDefinition;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use tokio::sync::RwLock;

pub(crate) use carpai_tool_core::intent_schema_property;
pub use carpai_tool_core::permissions::{
    PermissionBehavior, PermissionMode, PermissionResult, ToolFilterContext,
    ToolPermissionContext, ToolSafetyContext,
};
pub use carpai_tool_core::{
    define_tool, tool_defaults, build_tool_adapter, tool_matcher,
    StdinInputRequest, Tool, ToolContext, ToolExecutionMode,
};
pub use carpai_tool_types::{ToolImage, ToolOutput};

/// Registry of available tools (Shared-wrapped for lock monitoring)
///
/// Clone creates a fresh CompactionManager so each subagent gets independent
/// message history tracking. Tools and skills are shared via Shared/Arc.
pub struct Registry {
    tools: Shared<HashMap<String, Arc<dyn Tool>>>,
    skills: Arc<RwLock<SkillRegistry>>,
    compaction: Shared<CompactionManager>,
}

impl Clone for Registry {
    fn clone(&self) -> Self {
        Self {
            tools: self.tools.clone(),
            skills: self.skills.clone(),
            // Each clone gets a fresh CompactionManager to prevent parallel
            // subagents from corrupting each other's message history
            compaction: Shared::with_name(CompactionManager::new(), "compaction"),
        }
    }
}

impl Registry {
    fn shared_skills_registry() -> Arc<RwLock<SkillRegistry>> {
        SkillRegistry::shared_registry()
    }

    fn insert_tool<T>(tools: &mut HashMap<String, Arc<dyn Tool>>, name: &str, tool: T)
    where
        T: Tool + 'static,
    {
        tools.insert(name.into(), Arc::new(tool) as Arc<dyn Tool>);
    }

    fn insert_tool_timed<T>(
        tools: &mut HashMap<String, Arc<dyn Tool>>,
        timings: &mut Vec<(String, u128)>,
        name: &str,
        make_tool: impl FnOnce() -> T,
    ) where
        T: Tool + 'static,
    {
        let start = std::time::Instant::now();
        Self::insert_tool(tools, name, make_tool());
        timings.push((name.to_string(), start.elapsed().as_millis()));
    }

    /// Create a lightweight empty registry (no tools, no skill loading).
    /// Used by remote-mode clients that don't execute tools locally.
    pub fn empty() -> Self {
        Self {
            tools: Shared::with_name(HashMap::new(), "tool_registry"),
            skills: Arc::new(RwLock::new(SkillRegistry::default())),
            compaction: Shared::with_name(CompactionManager::new(), "compaction"),
        }
    }

    /// Base tools that are stateless and can be shared across sessions.
    /// Created once and cached in a OnceLock, then cloned (cheap Arc bumps) per session.
    fn base_tools(skills: &Arc<RwLock<SkillRegistry>>) -> HashMap<String, Arc<dyn Tool>> {
        use std::sync::OnceLock;
        static BASE: OnceLock<HashMap<String, Arc<dyn Tool>>> = OnceLock::new();
        let base = BASE.get_or_init(|| {
            let init_start = std::time::Instant::now();
            let mut timings = Vec::new();
            let mut m = HashMap::new();
            Self::insert_tool_timed(&mut m, &mut timings, "read", read::ReadTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "write", write::WriteTool::new);
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "agentgrep",
                agentgrep::AgentGrepTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "side_panel",
                side_panel::SidePanelTool::new,
            );
            Self::insert_tool_timed(&mut m, &mut timings, "edit", edit::EditTool::new);
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "multiedit",
                multiedit::MultiEditTool::new,
            );
            Self::insert_tool_timed(&mut m, &mut timings, "patch", patch::PatchTool::new);
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "apply_patch",
                apply_patch::ApplyPatchTool::new,
            );
            Self::insert_tool_timed(&mut m, &mut timings, "glob", glob::GlobTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "grep", grep::GrepTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "ls", ls::LsTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "bash", bash::BashTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "browser", browser::BrowserTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "open", open::OpenTool::new);
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "open_design",
                open_design::OpenDesignTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "meep_sim",
                meep_sim::MeepSimTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "kicad",
                kicad::KiCadTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "kicad_copilot",
                kicad_copilot::KiCadCopilotTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "ngspice",
                ngspice::NgspiceTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "webfetch",
                webfetch::WebFetchTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "websearch",
                websearch::WebSearchTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "codesearch",
                codesearch::CodeSearchTool::new,
            );
            Self::insert_tool_timed(&mut m, &mut timings, "invalid", invalid::InvalidTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "lsp", lsp::LspTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "todo", todo::TodoTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "bg", bg::BgTool::new);
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "enter_plan_mode",
                plan_mode::EnterPlanModeTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "exit_plan_mode",
                plan_mode::ExitPlanModeTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "swarm",
                communicate::CommunicateTool::new,
            );
            Self::insert_tool_timed(
                &mut m,
                &mut timings,
                "session_search",
                session_search::SessionSearchTool::new,
            );
            Self::insert_tool_timed(&mut m, &mut timings, "memory", memory::MemoryTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "goal", goal::GoalTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "gmail", gmail::GmailTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "schedule", ambient::ScheduleTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "selfdev", selfdev::SelfDevTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "batch_edit", batch_edit::BatchEditTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "review", review::ReviewTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "debug", debug_evaluate::DebugEvaluateTool::new);
            Self::insert_tool_timed(&mut m, &mut timings, "code_intel", code_intel::CodeIntelTool::new);
            let nonzero: Vec<String> = timings
                .iter()
                .filter(|(_, ms)| *ms > 0)
                .map(|(name, ms)| format!("{name}={ms}ms"))
                .collect();
            crate::logging::info(&format!(
                "[TIMING] registry_base_tools_init: total={}ms, nonzero=[{}]",
                init_start.elapsed().as_millis(),
                nonzero.join(", ")
            ));
            m
        });
        // Clone the Arc entries (cheap refcount bumps, not deep copies)
        let mut tools = base.clone();
        // SkillTool needs the skills registry reference (shared across sessions)
        Self::insert_tool(
            &mut tools,
            "skill_manage",
            skill::SkillTool::new(skills.clone()),
        );
        tools
    }

    pub async fn new(provider: Arc<dyn Provider>) -> Self {
        let start = std::time::Instant::now();
        let skills_start = std::time::Instant::now();
        let skills = Self::shared_skills_registry();
        let skills_ms = skills_start.elapsed().as_millis();
        let compaction_start = std::time::Instant::now();
        let compaction = Shared::with_name(CompactionManager::new(), "compaction");
        let compaction_ms = compaction_start.elapsed().as_millis();
        let registry_struct_start = std::time::Instant::now();
        let registry = Self {
            tools: Shared::with_name(HashMap::new(), "tool_registry"),
            skills: skills.clone(),
            compaction: compaction.clone(),
        };
        let registry_struct_ms = registry_struct_start.elapsed().as_millis();

        let base_start = std::time::Instant::now();
        let mut tools_map = Self::base_tools(&skills);
        let base_ms = base_start.elapsed().as_millis();

        // Per-session tools that need provider/registry references
        let session_tools_start = std::time::Instant::now();
        Self::insert_tool(
            &mut tools_map,
            "subagent",
            task::SubagentTool::new(provider, registry.clone()),
        );
        Self::insert_tool(
            &mut tools_map,
            "batch",
            batch::BatchTool::new(registry.clone()),
        );
        Self::insert_tool(
            &mut tools_map,
            "conversation_search",
            conversation_search::ConversationSearchTool::new(compaction),
        );

        // Build and test tools (workspace-aware, require workspace manager)
        if let Some(ws) = crate::workspace_manager::global_workspace() {
            Self::insert_tool(
                &mut tools_map,
                "build",
                crate::build_module::BuildTool::new(ws.clone()),
            );
            Self::insert_tool(
                &mut tools_map,
                "run_tests",
                crate::build_module::TestTool::new(ws.clone()),
            );
        }
        let session_tools_ms = session_tools_start.elapsed().as_millis();

        let write_start = std::time::Instant::now();
        *registry.tools.write().await = tools_map;
        let write_ms = write_start.elapsed().as_millis();
        crate::logging::info(&format!(
            "[TIMING] registry_new: skills={}ms, compaction={}ms, registry_struct={}ms, base_tools={}ms, session_tools={}ms, write={}ms, total={}ms",
            skills_ms,
            compaction_ms,
            registry_struct_ms,
            base_ms,
            session_tools_ms,
            write_ms,
            start.elapsed().as_millis()
        ));
        registry
    }

    /// Get all tool definitions for the API
    pub async fn definitions(
        &self,
        allowed_tools: Option<&HashSet<String>>,
    ) -> Vec<ToolDefinition> {
        let tools = self.tools.read().await;
        let mut defs: Vec<ToolDefinition> = tools
            .iter()
            .filter(|(name, _)| allowed_tools.map(|set| set.contains(*name)).unwrap_or(true))
            .map(|(name, tool)| {
                let mut def = tool.to_definition();
                // Use registry key as the tool name (important for MCP tools where
                // the registry key is "mcp__server__tool" but Tool::name() returns
                // just the raw tool name)
                if def.name != *name {
                    def.name = name.clone();
                }
                def
            })
            .collect();

        // Sort by name for deterministic ordering - critical for prompt cache hits
        defs.sort_by(|a, b| a.name.cmp(&b.name));
        defs
    }

    pub async fn tool_names(&self) -> Vec<String> {
        let tools = self.tools.read().await;
        tools.keys().cloned().collect()
    }

    /// Enable test mode for memory tools (isolated storage)
    /// Called when session is marked as debug
    pub async fn enable_memory_test_mode(&self) {
        let mut tools = self.tools.write().await;

        // Replace memory tool with test version
        tools.insert(
            "memory".to_string(),
            Arc::new(memory::MemoryTool::new_test()) as Arc<dyn Tool>,
        );

        crate::logging::info("Memory test mode enabled - using isolated storage");
    }

    /// Resolve tool name aliases.
    ///
    /// First tries primary names, then checks each tool's `aliases()` for matches.
    /// This approach lets each tool declare its own aliases (Claude Code pattern),
    /// while maintaining backward compatibility with the hardcoded OAuth mappings.
    fn resolve_tool_name<'a>(tools: &'a HashMap<String, Arc<dyn Tool>>, name: &'a str) -> Option<&'a str> {
        // Quick check: direct match
        if tools.contains_key(name) {
            return Some(name);
        }

        // Check hardcoded OAuth aliases (backward compat)
        let legacy_alias = match name {
            "communicate" => "swarm",
            "task" | "task_runner" => "subagent",
            "launch" => "open",
            "shell_exec" => "bash",
            "file_read" => "read",
            "file_write" => "write",
            "file_edit" => "edit",
            "file_glob" => "glob",
            "file_grep" => "grep",
            "todoread" | "todowrite" | "todo_read" | "todo_write" => "todo",
            _ => return None,
        };
        if tools.contains_key(legacy_alias) {
            return Some(legacy_alias);
        }

        // Check per-tool aliases() — inspired by Claude Code's toolMatchesName()
        for (primary_name, tool) in tools.iter() {
            if tool.aliases().contains(&name) {
                return Some(primary_name);
            }
        }

        None
    }

    /// Estimate token count for a string (chars / 4, matching compaction heuristic)
    fn estimate_tokens(s: &str) -> usize {
        crate::util::estimate_tokens(s) as usize
    }

    /// Maximum fraction of context budget a single tool output may consume.
    /// Outputs that would push total context beyond this are truncated.
    const CONTEXT_GUARD_THRESHOLD: f32 = 0.90;

    /// Maximum fraction of context budget a single tool output may occupy.
    /// Even if we have room, a single output shouldn't dominate the context.
    const SINGLE_OUTPUT_MAX_FRACTION: f32 = 0.30;

    /// Execute a tool by name
    pub async fn execute(&self, name: &str, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let tools = self.tools.read().await;
        let resolved_name = match Self::resolve_tool_name(&tools, name) {
            Some(n) => n.to_string(),
            None => return Err(anyhow::anyhow!("Unknown tool: {}", name)),
        };
        let tool = tools
            .get(&resolved_name)
            .ok_or_else(|| anyhow::anyhow!("Unknown tool: {}", name))?
            .clone();

        // Drop the lock before executing
        drop(tools);

        // ===== 工具输入预验证（借鉴 Claude Code 的 validateInput）=====
        // 使用 ToolLifecycle trait 进行输入验证，捕获参数错误
        #[cfg(feature = "claude-code-validate")]
        {
            use crate::tool::lifecycle::{ToolLifecycle, ValidationResult};
            // 尝试将 Arc<dyn Tool> 转为 &dyn ToolLifecycle
            let tool_ref: &dyn ToolLifecycle = &*tool;
            match tool_ref.validate_input(&input).await {
                ValidationResult::Error(msg) => {
                    return Err(anyhow::anyhow!("工具 '{}' 输入验证失败: {}", resolved_name, msg));
                }
                ValidationResult::Warning(msg) => {
                    tracing::warn!("工具 '{}' 输入验证警告: {}", resolved_name, msg);
                }
                ValidationResult::Valid => {}
            }
        }

        let started_at = std::time::Instant::now();
        let result = tool.execute(input.clone(), ctx).await;
        let latency_ms = started_at.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;

        crate::telemetry::record_tool_execution(&resolved_name, &input, result.is_ok(), latency_ms);

        let mut output = result?;

        // Context overflow guard: check if this output would push us over the limit
        output = self.guard_context_overflow(&resolved_name, output).await;

        Ok(output)
    }

    /// Check if a tool output would overflow the context window and truncate if needed.
    /// Returns the (possibly truncated) output.
    async fn guard_context_overflow(&self, tool_name: &str, output: ToolOutput) -> ToolOutput {
        let compaction = self.compaction.read().await;
        let budget = compaction.token_budget();
        if budget == 0 {
            return output;
        }

        let current_tokens = compaction.effective_token_count();
        let output_tokens = Self::estimate_tokens(&output.output);

        // Check 1: Would adding this output push us over the safety threshold?
        let projected = current_tokens + output_tokens;
        let threshold_tokens = (budget as f32 * Self::CONTEXT_GUARD_THRESHOLD) as usize;

        // Check 2: Is this single output unreasonably large relative to budget?
        let single_max_tokens = (budget as f32 * Self::SINGLE_OUTPUT_MAX_FRACTION) as usize;

        let needs_truncation = projected > threshold_tokens || output_tokens > single_max_tokens;

        if !needs_truncation {
            return output;
        }

        // Calculate how many tokens we can afford for this output
        let remaining = if current_tokens < threshold_tokens {
            threshold_tokens - current_tokens
        } else {
            // Already over threshold — allow a small amount for the error message
            budget / 50 // ~2% of budget for the truncation notice
        };
        let max_tokens = remaining.min(single_max_tokens);

        // Convert token limit back to approximate character limit
        let max_chars = max_tokens * 4;

        if output.output.len() <= max_chars {
            return output;
        }

        crate::logging::info(&format!(
            "Context guard: truncating {} output from ~{}k to ~{}k tokens \
             (context: {}k/{}k, {:.0}% used)",
            tool_name,
            output_tokens / 1000,
            max_tokens / 1000,
            current_tokens / 1000,
            budget / 1000,
            (current_tokens as f32 / budget as f32) * 100.0,
        ));

        // Truncate the output, keeping the beginning (usually most relevant)
        let truncated = if max_chars > 200 {
            // Keep beginning of output + truncation notice
            let kept = &output.output[..output.output.floor_char_boundary(max_chars - 150)];
            format!(
                "{}\n\n⚠️ OUTPUT TRUNCATED: This tool output was {:.0}k tokens which would \
                 exceed the context window ({:.0}k/{}k tokens used, {}k budget). \
                 Only the first ~{:.0}k tokens are shown. Use more targeted queries \
                 (e.g., smaller line ranges, specific grep patterns) to get the content \
                 you need without exceeding context limits.",
                kept,
                output_tokens as f32 / 1000.0,
                current_tokens as f32 / 1000.0,
                budget / 1000,
                budget / 1000,
                max_tokens as f32 / 1000.0,
            )
        } else {
            // Context is almost completely full — just return error
            format!(
                "⚠️ CONTEXT LIMIT REACHED: Cannot return this tool output (~{:.0}k tokens) \
                 because the context window is nearly full ({:.0}k/{}k tokens). \
                 Consider using /compact to free up space, or use more targeted queries.",
                output_tokens as f32 / 1000.0,
                current_tokens as f32 / 1000.0,
                budget / 1000,
            )
        };

        ToolOutput {
            output: truncated,
            title: output.title,
            metadata: output.metadata,
            images: output.images,
        }
    }

    /// Register a tool dynamically (for MCP tools, etc.)
    pub async fn register(&self, name: String, tool: Arc<dyn Tool>) {
        let mut tools = self.tools.write().await;
        tools.insert(name, tool);
    }

    /// Register MCP tools (MCP management and server tools)
    /// Connections happen in background to avoid blocking startup.
    /// If `event_tx` is provided, sends an McpStatus event when connections complete.
    /// If `shared_pool` is provided, shared servers reuse processes from the pool.
    pub async fn register_mcp_tools(
        &self,
        event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::protocol::ServerEvent>>,
        shared_pool: Option<std::sync::Arc<crate::mcp::SharedMcpPool>>,
        session_id: Option<String>,
    ) {
        use crate::mcp::McpManager;
        use std::sync::Arc;
        use tokio::sync::RwLock;

        let mcp_manager = if let Some(pool) = shared_pool {
            let sid = session_id.unwrap_or_else(|| "unknown".to_string());
            Arc::new(RwLock::new(McpManager::with_shared_pool(pool, sid)))
        } else {
            Arc::new(RwLock::new(McpManager::new()))
        };

        // Register MCP management tool immediately (with registry for dynamic tool registration)
        let mcp_tool =
            mcp::McpManagementTool::new(Arc::clone(&mcp_manager)).with_registry(self.clone());
        self.register("mcp".to_string(), Arc::new(mcp_tool) as Arc<dyn Tool>)
            .await;

        // Check if we have servers to connect to
        let server_count = {
            let manager = mcp_manager.read().await;
            manager.config().servers.len()
        };

        if server_count > 0 {
            crate::logging::info(&format!("MCP: Found {} server(s) in config", server_count));

            // Send immediate "connecting" status so the TUI shows loading state
            // Server names with count 0 means "connecting..."
            if let Some(ref tx) = event_tx {
                let server_names: Vec<String> = {
                    let manager = mcp_manager.read().await;
                    manager
                        .config()
                        .servers
                        .keys()
                        .map(|name| format!("{}:0", name))
                        .collect()
                };
                let _ = tx.send(crate::protocol::ServerEvent::McpStatus {
                    servers: server_names,
                });
            }

            // Spawn connection and tool registration in background
            let registry = self.clone();
            tokio::spawn(async move {
                let (successes, failures) = {
                    let manager = mcp_manager.write().await;
                    manager.connect_all().await.unwrap_or((0, Vec::new()))
                };

                if successes > 0 {
                    crate::logging::info(&format!("MCP: Connected to {} server(s)", successes));
                }
                if !failures.is_empty() {
                    for (name, error) in &failures {
                        crate::logging::error(&format!("MCP '{}' failed: {}", name, error));
                    }
                }

                // Register MCP server tools and collect server info
                let tools = crate::mcp::create_mcp_tools(Arc::clone(&mcp_manager)).await;
                let mut server_counts: std::collections::BTreeMap<String, usize> =
                    std::collections::BTreeMap::new();
                for (name, tool) in &tools {
                    if let Some(rest) = name.strip_prefix("mcp__")
                        && let Some((server, _)) = rest.split_once("__")
                    {
                        *server_counts.entry(server.to_string()).or_default() += 1;
                    }
                    registry.register(name.clone(), tool.clone()).await;
                }

                // Notify client of MCP status
                if let Some(tx) = event_tx {
                    let servers: Vec<String> = server_counts
                        .into_iter()
                        .map(|(name, count)| format!("{}:{}", name, count))
                        .collect();
                    let _ = tx.send(crate::protocol::ServerEvent::McpStatus { servers });
                }
            });
        }
    }

    /// Register self-dev tools (only for canary/self-dev sessions)
    pub async fn register_selfdev_tools(&self) {
        // Self-dev management tool
        let selfdev_tool = selfdev::SelfDevTool::new();
        self.register(
            "selfdev".to_string(),
            Arc::new(selfdev_tool) as Arc<dyn Tool>,
        )
        .await;

        // Debug socket tool for direct debug socket access
        let debug_socket_tool = debug_socket::DebugSocketTool::new();
        self.register(
            "debug_socket".to_string(),
            Arc::new(debug_socket_tool) as Arc<dyn Tool>,
        )
        .await;
    }

    /// Register ambient-mode tools (only for ambient sessions)
    pub async fn register_ambient_tools(&self) {
        self.register(
            "end_ambient_cycle".to_string(),
            Arc::new(ambient::EndAmbientCycleTool::new()) as Arc<dyn Tool>,
        )
        .await;

        self.register(
            "schedule_ambient".to_string(),
            Arc::new(ambient::ScheduleAmbientTool::new()) as Arc<dyn Tool>,
        )
        .await;

        self.register(
            "request_permission".to_string(),
            Arc::new(ambient::RequestPermissionTool::new()) as Arc<dyn Tool>,
        )
        .await;

        self.register(
            "send_message".to_string(),
            Arc::new(ambient::SendChannelMessageTool::new()) as Arc<dyn Tool>,
        )
        .await;
    }

    /// Unregister a tool
    pub async fn unregister(&self, name: &str) -> Option<Arc<dyn Tool>> {
        let mut tools = self.tools.write().await;
        tools.remove(name)
    }

    /// Unregister all tools matching a prefix
    pub async fn unregister_prefix(&self, prefix: &str) -> Vec<String> {
        let mut tools = self.tools.write().await;
        // Drain-filter pattern avoids allocating a separate key vec
        let to_remove: Vec<String> = tools
            .keys()
            .filter(|k| k.starts_with(prefix)).cloned()
            .collect();
        for name in &to_remove {
            tools.remove(name);
        }
        to_remove
    }

    /// Get shared access to the skill registry
    pub fn skills(&self) -> Arc<RwLock<SkillRegistry>> {
        self.skills.clone()
    }

    /// Get shared access to the compaction manager
    pub fn compaction(&self) -> Shared<CompactionManager> {
        self.compaction.clone()
    }

    /// Get all tools (names + Arc references) — 源自 Claude Code 的 `getAllBaseTools()` 模式
    pub async fn get_all_tools(&self) -> Vec<(String, Arc<dyn Tool>)> {
        let tools = self.tools.read().await;
        tools.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// Filter tools by filter context — 源自 Claude Code 的 `getTools(permissionContext)` + `filterToolsByDenyRules()`
    pub async fn filter_tools(&self, filter: &ToolFilterContext) -> Vec<(String, Arc<dyn Tool>)> {
        let tools = self.tools.read().await;
        tools
            .iter()
            .filter(|(name, tool)| {
                // Check deny list
                if filter.denied_tool_names.contains(*name) {
                    return false;
                }
                // Check allow list
                if let Some(ref allowed) = filter.allowed_tool_names
                    && !allowed.contains(*name) {
                        return false;
                    }
                // Check enabled
                if !tool.is_enabled() {
                    return false;
                }
                true
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Assemble tool pool — 源自 Claude Code 的 `assembleToolPool()`
    /// 将内置工具与外部工具（如 MCP 工具）合并，去重，排序
    pub async fn assemble_tool_pool(
        &self,
        filter: &ToolFilterContext,
        external_tools: Vec<(String, Arc<dyn Tool>)>,
    ) -> Vec<ToolDefinition> {
        let mut definitions = Vec::new();

        // 1. 获取内置工具定义
        let builtin = self.definitions(filter.allowed_tool_names.as_ref()).await;
        definitions.extend(builtin);

        // 2. 添加外部工具（去重：内置优先）
        let builtin_names: std::collections::HashSet<String> =
            definitions.iter().map(|d| d.name.clone()).collect();
        for (name, tool) in external_tools {
            if !builtin_names.contains(&name) && tool.is_enabled() {
                let mut def = tool.to_definition();
                if def.name != name {
                    def.name = name;
                }
                definitions.push(def);
            }
        }

        // 3. 按名称排序 — 提示缓存稳定性的关键（源自 Claude Code）
        definitions.sort_by(|a, b| a.name.cmp(&b.name));
        definitions
    }
}

#[cfg(test)]
mod tests;
