#![cfg_attr(test, allow(clippy::await_holding_lock))]

mod compaction;
pub mod concurrency_integration;
mod cross_file_repair;
mod environment;
mod interrupts;
mod messages;
mod prompting;
mod provider;
mod response_recovery;
mod status;
mod streaming;
mod tools;
mod turn_execution;
mod turn_isolated;
mod turn_loops;
mod turn_strategy;
mod turn_streaming_broadcast;
mod turn_streaming_mpsc;
mod utils;
pub mod isolation_integration;
pub mod startup_wiring;
pub mod remaining_wiring;
pub mod enterprise_loop;    // 🔄 Enterprise OODA+Evaluate 循环

use self::streaming::{
    send_stream_keepalive_broadcast, send_stream_keepalive_mpsc, stream_keepalive_ticker,
};
use crate::token_budget::TokenBudgetTracker;
use self::tools::{print_tool_summary, tool_output_to_content_blocks, PendingNativeTool, NativeToolOutcome};
use self::utils::trace_enabled;
use crate::build;
use crate::bus::{Bus, BusEvent, SubagentStatus, ToolEvent, ToolStatus};
use crate::cache_tracker::CacheTracker;
use crate::compaction::CompactionEvent;
use crate::id;
use crate::logging;
use crate::message::{
    ContentBlock, Message, Role, StreamEvent, TOOL_OUTPUT_MISSING_TEXT, ToolCall, ToolDefinition,
};
use crate::protocol::{HistoryMessage, ServerEvent};
use crate::provider::{NativeToolResult, Provider};
use crate::session::{GitState, Session, SessionStatus, StoredDisplayRole, StoredMessage};
use crate::skill::SkillRegistry;
use crate::tool::{Registry, ToolContext, ToolExecutionMode};
use anyhow::Result;
use futures::StreamExt;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};

use interrupts::{NoToolCallOutcome, PostToolInterruptOutcome};
pub use carpai_agent_runtime::{
    BackgroundToolSignal, GracefulShutdownSignal, InterruptSignal, SoftInterruptMessage,
    SoftInterruptQueue, SoftInterruptSource, StreamError,
};
pub use self::turn_strategy::{StandardTurnStrategy, TurnStrategy};

const JCODE_NATIVE_TOOLS: &[&str] = &["selfdev", "communicate"];
static RECOVERED_TEXT_WRAPPED_TOOL_CALLS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static JCODE_REPO_SOURCE_STATE: LazyLock<(Option<String>, Option<bool>)> = LazyLock::new(|| {
    crate::build::get_repo_dir()
        .map(|repo_dir| {
            (
                build::current_git_hash(&repo_dir).ok(),
                build::is_working_tree_dirty(&repo_dir).ok(),
            )
        })
        .unwrap_or((None, None))
});
static WORKING_GIT_STATE_CACHE: LazyLock<StdMutex<HashMap<PathBuf, Option<GitState>>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));
const STREAM_KEEPALIVE_PONG_ID: u64 = 0;

/// Token usage from the last API request
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
}

#[derive(Debug, Clone)]
struct RewindUndoSnapshot {
    messages: Vec<StoredMessage>,
    provider_session_id: Option<String>,
    session_provider_session_id: Option<String>,
    visible_message_count: usize,
}

pub struct Agent {
    provider: Arc<dyn Provider>,
    registry: Registry,
    skills: Arc<SkillRegistry>,
    session: Session,
    active_skill: Option<String>,
    allowed_tools: Option<HashSet<String>>,
    provider_session_id: Option<String>,
    last_upstream_provider: Option<String>,
    last_connection_type: Option<String>,
    last_status_detail: Option<String>,
    pending_alerts: Vec<String>,
    current_turn_system_reminder: Option<String>,
    tool_call_ids: HashSet<String>,
    tool_result_ids: HashSet<String>,
    tool_output_scan_index: usize,
    soft_interrupt_queue: SoftInterruptQueue,
    background_tool_signal: InterruptSignal,
    graceful_shutdown: InterruptSignal,
    cache_tracker: CacheTracker,
    last_usage: TokenUsage,
    locked_tools: Option<Vec<ToolDefinition>>,
    system_prompt_override: Option<String>,
    memory_enabled: bool,
    rewind_undo_snapshot: Option<RewindUndoSnapshot>,
    stdin_request_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::tool::StdinInputRequest>>,
    token_budget_tracker: TokenBudgetTracker,
    workspace_manager: Option<Arc<crate::workspace_manager::WorkspaceManager>>,
    // ===== 强基计划新增 =====
    /// [I-01] MCP工具名称列表，自动注入到Agent工具列表
    mcp_tool_names: Vec<String>,
    /// [I-02] 最近编辑的文件路径，用于跨文件修复检查
    recent_edit_files: Vec<String>,
    /// [一致性保证] 文件编辑快照 (path, old_content) 用于回滚
    file_snapshots: Vec<(std::path::PathBuf, String)>,
    /// 启用并发工具执行 (三段式: 验证→并发→结果处理)
    pub tool_concurrent_enabled: bool,
    // ===== Phase 3 新增功能 =====
    /// MCP工具发现引擎 (自动推荐相关工具)
    mcp_discovery_engine: Option<Arc<crate::mcp::ToolDiscoveryEngine>>,
    /// MCP工作流编排器 (串联多个工具执行)
    mcp_orchestrator: Option<Arc<crate::mcp::WorkflowOrchestrator>>,
    /// MCP审计日志记录器 (记录所有工具调用)
    mcp_audit_logger: Option<Arc<crate::mcp::AuditLogger>>,
    /// Agent 隔离引擎 (Pooled/Cache/Worktree/Sandbox/Remote)
    pub isolation_engine: Option<carpai_tool_core::agent_isolation::AgentIsolationEngine>,
    // ===== [Wiring] 接入增强模块 =====
    /// 模块接线器 (HookRegistry + PermissionEngine + StableContextBuilder)
    pub wiring: crate::agent::startup_wiring::AgentWiring,
}

impl Agent {
    pub fn set_working_directory(&mut self, path: &str) -> anyhow::Result<()> {
        self.session.working_dir = Some(path.to_string());
        Ok(())
    }

    pub fn append_system_prompt(&mut self, prompt: &str) -> anyhow::Result<()> {
        self.system_prompt_override = Some(prompt.to_string());
        Ok(())
    }

    pub fn set_max_tokens(&mut self, _max_tokens: u32) {
        // Temporarily not implemented
    }

    pub fn set_temperature(&mut self, _temperature: f64) {
        // Temporarily not implemented
    }

    pub async fn query(&self, _query: &str) -> anyhow::Result<String> {
        Ok(String::from("print query not implemented yet"))
    }

    pub async fn query_json(&self, _query: &str) -> anyhow::Result<serde_json::Value> {
        Ok(serde_json::Value::String(String::from("print query_json not implemented yet")))
    }

    pub async fn query_stream(&self, _query: &str) -> anyhow::Result<tokio_stream::Empty<()>> {
        Ok(tokio_stream::empty())
    }

    fn should_track_client_cache(&self) -> bool {
        match std::env::var("JCODE_TRACK_CLIENT_CACHE") {
            Ok(value) => {
                let value = value.trim();
                !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
            }
            Err(_) => false,
        }
    }

    fn build_base(
        provider: Arc<dyn Provider>,
        registry: Registry,
        session: Session,
        allowed_tools: Option<HashSet<String>>,
    ) -> Self {
        let skills = SkillRegistry::shared_snapshot();
        // [Wiring] 绑定并发优化器到 Agent (500 RPS, P99 <2s)
        crate::agent::concurrency_integration::bind_to_agent();
        // [Wiring] 初始化剩余模块 (CircuitBreaker + Backpressure + AuditChain)
        crate::agent::remaining_wiring::init_all_remaining_wiring();
        Self {
            provider,
            registry,
            skills,
            session,
            active_skill: None,
            allowed_tools,
            provider_session_id: None,
            last_upstream_provider: None,
            last_connection_type: None,
            last_status_detail: None,
            pending_alerts: Vec::new(),
            current_turn_system_reminder: None,
            tool_call_ids: HashSet::new(),
            tool_result_ids: HashSet::new(),
            tool_output_scan_index: 0,
            soft_interrupt_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            background_tool_signal: InterruptSignal::new(),
            graceful_shutdown: InterruptSignal::new(),
            cache_tracker: CacheTracker::new(),
            last_usage: TokenUsage::default(),
            locked_tools: None,
            system_prompt_override: None,
            memory_enabled: crate::config::config().features.memory,
            rewind_undo_snapshot: None,
            stdin_request_tx: None,
            token_budget_tracker: TokenBudgetTracker::from_config(),
            workspace_manager: crate::workspace_manager::global_workspace(),
            mcp_tool_names: Vec::new(),
            recent_edit_files: Vec::new(),
            file_snapshots: Vec::new(),
            tool_concurrent_enabled: false,
            // Phase 3 features (initialized as None, can be set later)
            mcp_discovery_engine: None,
            mcp_orchestrator: None,
            mcp_audit_logger: None,
            // [Wiring] 初始化增强模块 (HookRegistry + PermissionEngine + StableContextBuilder)
            wiring: crate::agent::startup_wiring::AgentWiring::for_agent(crate::prompt::DEFAULT_SYSTEM_PROMPT),
            isolation_engine: None,
        }
    }

    fn current_skills_snapshot(&self) -> Arc<SkillRegistry> {
        self.registry
            .skills()
            .try_read()
            .map(|skills| Arc::new(skills.clone()))
            .unwrap_or_else(|_| self.skills.clone())
    }

    pub fn available_skill_names(&self) -> Vec<String> {
        self.current_skills_snapshot()
            .list()
            .iter()
            .map(|skill| skill.name.clone())
            .collect()
    }

    pub fn new(provider: Arc<dyn Provider>, registry: Registry) -> Self {
        let mut agent = Self::build_base(provider, registry, Session::create(None, None), None);
        agent.session.mark_active();
        agent.session.model = Some(agent.provider.model());
        agent.session.provider_key =
            crate::session::derive_session_provider_key(agent.provider.name());
        agent.session.ensure_initial_session_context_message();
        agent.seed_compaction_from_session();
        agent.log_env_snapshot("create");
        crate::telemetry::begin_session_with_parent(
            agent.provider.name(),
            &agent.provider.model(),
            agent.session.parent_id.clone(),
            false,
        );
        agent.tool_concurrent_enabled = true;
        // [Wiring] MCP discovery auto-enable
        crate::agent::remaining_wiring::enable_mcp_discovery_on_agent(&mut agent);
        agent
    }

    // ===== Phase 3: MCP Enhanced Features =====

    /// Enable MCP tool discovery engine
    pub fn enable_mcp_discovery(
        &mut self,
        registry: Arc<crate::mcp::DynamicToolRegistry>,
        config: crate::mcp::DiscoveryConfig,
    ) {
        let engine = Arc::new(crate::mcp::ToolDiscoveryEngine::new(config, registry));
        self.mcp_discovery_engine = Some(engine);
    }

    /// Enable MCP workflow orchestrator
    pub fn enable_mcp_orchestrator(
        &mut self,
        registry: Arc<crate::mcp::DynamicToolRegistry>,
    ) {
        let orchestrator = Arc::new(crate::mcp::WorkflowOrchestrator::new(registry));
        self.mcp_orchestrator = Some(orchestrator);
    }

    /// Enable MCP audit logging
    pub fn enable_mcp_audit_logging(&mut self) {
        let logger = Arc::new(crate::mcp::AuditLogger::new());
        self.mcp_audit_logger = Some(logger);
    }

    /// Discover relevant MCP tools for a query
    pub async fn discover_mcp_tools(&self, query: &str) -> Option<crate::mcp::DiscoveryResult> {
        if let Some(ref engine) = self.mcp_discovery_engine {
            match engine.discover(query).await {
                Ok(result) => Some(result),
                Err(e) => {
                    tracing::warn!("MCP tool discovery failed: {}", e);
                    None
                }
            }
        } else {
            None
        }
    }

    /// Execute an MCP workflow
    pub async fn execute_mcp_workflow(
        &self,
        workflow: &crate::mcp::Workflow,
        inputs: std::collections::HashMap<String, serde_json::Value>,
    ) -> Option<crate::mcp::WorkflowResult> {
        if let Some(ref orchestrator) = self.mcp_orchestrator {
            match orchestrator.execute(workflow, inputs).await {
                Ok(result) => Some(result),
                Err(e) => {
                    tracing::error!("MCP workflow execution failed: {}", e);
                    None
                }
            }
        } else {
            None
        }
    }

    /// Record MCP tool invocation in audit log
    pub async fn record_mcp_audit(
        &self,
        tool_name: String,
        params: Option<serde_json::Value>,
        result: Option<serde_json::Value>,
        success: bool,
        error_message: Option<String>,
        duration_ms: u64,
    ) {
        if let Some(ref logger) = self.mcp_audit_logger {
            let user_id = self.session.user_id.clone();
            let session_id = Some(self.session.id.clone());
            
            if let Err(e) = logger.record_invocation(
                user_id,
                session_id,
                tool_name,
                params,
                result,
                success,
                error_message,
                duration_ms,
            ).await {
                tracing::warn!("Failed to record MCP audit log: {}", e);
            }
        }
    }

    /// Get MCP audit statistics
    pub async fn get_mcp_audit_stats(&self) -> Option<crate::mcp::AuditLogStats> {
        if let Some(ref logger) = self.mcp_audit_logger {
            Some(logger.get_stats().await)
        } else {
            None
        }
    }

    pub fn new_with_session(
        provider: Arc<dyn Provider>,
        registry: Registry,
        session: Session,
        allowed_tools: Option<HashSet<String>>,
    ) -> Self {
        let mut agent = Self::build_base(provider, registry, session, allowed_tools);
        agent.session.mark_active();
        if agent.session.provider_key.is_none() {
            agent.session.provider_key =
                crate::session::derive_session_provider_key(agent.provider.name());
        }
        if let Some(model) = agent.session.model.clone() {
            if let Err(e) =
                crate::provider::set_model_with_auth_refresh(agent.provider.as_ref(), &model)
            {
                logging::error(&format!(
                    "Failed to restore session model '{}': {}",
                    model, e
                ));
            }
        } else {
            agent.session.model = Some(agent.provider.model());
        }
        agent.restore_reasoning_effort_from_session();
        agent.session.ensure_initial_session_context_message();
        agent.sync_memory_dedup_state_from_session();
        agent.seed_compaction_from_session();
        agent.log_env_snapshot("attach");
        crate::telemetry::begin_session_with_parent(
            agent.provider.name(),
            &agent.provider.model(),
            agent.session.parent_id.clone(),
            false,
        );
        agent.tool_concurrent_enabled = true;
        crate::agent::remaining_wiring::enable_mcp_discovery_on_agent(&mut agent);
        agent
    }

    fn seed_compaction_from_session(&mut self) {
        logging::info(&format!(
            "seed_compaction_from_session: session has {} messages",
            self.session.messages.len()
        ));
        let compaction = self.registry.compaction();
        let mut manager = match compaction.try_write() {
            Some(manager) => manager,
            None => {
                logging::warn(
                    "seed_compaction_from_session: compaction lock unavailable, skipping restore",
                );
                return;
            }
        };
        manager.reset();
        let budget = self.provider.context_window();
        manager.set_budget(budget);
        if let Some(state) = self.session.compaction.as_ref() {
            manager.restore_persisted_stored_state_with(state, &self.session.messages);
        } else {
            manager.seed_restored_stored_messages_with(&self.session.messages);
        }
        let sanitized_state = if manager.discard_oversized_openai_native_compaction() {
            Some(manager.persisted_state())
        } else {
            None
        };
        logging::info(&format!(
            "seed_compaction_from_session: seeded compaction with {} messages",
            self.session.messages.len()
        ));
        drop(manager);
        if let Some(state) = sanitized_state {
            self.session.compaction = state;
            self.persist_session_best_effort("sanitized oversized OpenAI native compaction");
        }
    }

    fn sync_memory_dedup_state_from_session(&self) {
        crate::memory::sync_injected_memories(
            &self.session.id,
            &self.session.injected_memory_ids(),
        );
    }

    fn record_memory_injection_in_session(&mut self, memory: &crate::memory::PendingMemory) {
        let count = memory.count.max(1);
        let age_ms = memory.computed_at.elapsed().as_millis() as u64;
        let summary = if count == 1 {
            "🧠 auto-recalled 1 memory".to_string()
        } else {
            format!("🧠 auto-recalled {} memories", count)
        };
        let display_prompt = memory.display_prompt.clone().unwrap_or_else(|| {
            if memory.prompt.trim().is_empty() {
                "# Memory\n\n## Notes\n1. (empty injection payload)".to_string()
            } else {
                memory.prompt.clone()
            }
        });

        self.session.record_memory_injection(
            summary,
            display_prompt,
            count as u32,
            age_ms,
            memory.memory_ids.clone(),
        );
        if let Err(err) = self.session.save() {
            logging::warn(&format!(
                "Failed to persist memory injection for session {}: {}",
                self.session.id, err
            ));
        }
    }

    fn persist_session_best_effort(&mut self, context: &str) {
        if let Err(err) = self.session.save() {
            logging::warn(&format!(
                "Failed to persist {} for session {}: {}",
                context, self.session.id, err
            ));
        }
    }

    fn reset_runtime_state_for_session_change(&mut self) {
        self.active_skill = None;
        self.last_upstream_provider = None;
        self.last_connection_type = None;
        self.last_status_detail = None;
        self.pending_alerts.clear();
        self.current_turn_system_reminder = None;
        self.reset_tool_output_tracking();
        if let Ok(mut queue) = self.soft_interrupt_queue.lock() {
            queue.clear();
        }
        self.background_tool_signal.reset();
        self.graceful_shutdown.reset();
        self.cache_tracker.reset();
        self.last_usage = TokenUsage::default();
        self.locked_tools = None;
        self.rewind_undo_snapshot = None;
    }

    fn sync_session_compaction_state_from_manager(
        &mut self,
        manager: &crate::compaction::CompactionManager,
    ) {
        let new_state = manager.persisted_state();
        if self.session.compaction != new_state {
            self.session.compaction = new_state;
            if let Err(err) = self.session.save() {
                logging::error(&format!(
                    "Failed to persist compaction state for session {}: {}",
                    self.session.id, err
                ));
            }
        }
    }

    fn apply_openai_native_compaction(
        &mut self,
        encrypted_content: String,
        compacted_count: usize,
    ) -> Result<()> {
        let encrypted_content_len = encrypted_content.len();
        let (summary_text, openai_encrypted_content) =
            if crate::provider::openai_request::openai_encrypted_content_is_sendable(
                &encrypted_content,
            ) {
                (String::new(), Some(encrypted_content))
            } else {
                logging::warn(&format!(
                    "Discarding oversized OpenAI native compaction payload before persist ({} chars)",
                    encrypted_content_len,
                ));
                (
                    crate::provider::openai_request::openai_encrypted_content_fallback_summary(
                        encrypted_content_len,
                    ),
                    None,
                )
            };
        let state = crate::session::StoredCompactionState {
            summary_text,
            openai_encrypted_content,
            covers_up_to_turn: compacted_count,
            original_turn_count: compacted_count,
            compacted_count,
        };

        self.session.compaction = Some(state.clone());
        let compaction = self.registry.compaction();
        if let Some(mut manager) = compaction.try_write() {
            manager.set_budget(self.provider.context_window());
            manager.restore_persisted_stored_state_with(&state, &self.session.messages);
        }

        self.cache_tracker.reset();
        self.locked_tools = None;
        self.provider_session_id = None;
        self.session.provider_session_id = None;
        self.session.save()?;
        crate::runtime_memory_log::emit_event(
            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                "native_compaction_applied",
                "provider_native_compaction_persisted",
            )
            .with_session_id(self.session.id.clone())
            .force_attribution(),
        );
        Ok(())
    }

    fn messages_for_provider(&mut self) -> (Vec<Message>, Option<CompactionEvent>) {
        if self.provider.supports_compaction() || self.session.compaction.is_some() {
            let compaction = self.registry.compaction();
            match compaction.try_write() {
                Some(mut manager) => {
                    let discarded_oversized_native =
                        manager.discard_oversized_openai_native_compaction();
                    let messages = {
                        let all_messages = self.session.provider_messages();
                        if self.provider.supports_compaction() {
                            let action =
                                manager.ensure_context_fits(all_messages, self.provider.clone());
                            match action {
                                crate::compaction::CompactionAction::BackgroundStarted {
                                    trigger,
                                } => {
                                    logging::info(&format!(
                                        "Background compaction started ({})",
                                        trigger
                                    ));
                                }
                                crate::compaction::CompactionAction::HardCompacted(dropped) => {
                                    logging::warn(&format!(
                                        "Emergency hard compact: dropped {} messages (context was critical)",
                                        dropped
                                    ));
                                }
                                crate::compaction::CompactionAction::None => {}
                            }
                        }
                        manager.messages_for_api_with(all_messages)
                    };
                    let event = if self.provider.supports_compaction() {
                        manager.take_compaction_event()
                    } else {
                        None
                    };
                    if event.is_some() || discarded_oversized_native {
                        self.sync_session_compaction_state_from_manager(&manager);
                    }
                    let user_count = messages
                        .iter()
                        .filter(|message| matches!(message.role, Role::User))
                        .count();
                    let assistant_count = messages.len().saturating_sub(user_count);
                    logging::info(&format!(
                        "messages_for_provider (compaction): returning {} messages (user={}, assistant={})",
                        messages.len(),
                        user_count,
                        assistant_count,
                    ));
                    return (messages, event);
                }
                None => {
                    logging::info("messages_for_provider: compaction lock failed, using session");
                }
            };
        }

        let all_messages = self.session.provider_messages();
        let messages = all_messages.to_vec();
        let user_count = messages
            .iter()
            .filter(|message| matches!(message.role, Role::User))
            .count();
        let assistant_count = messages.len().saturating_sub(user_count);
        logging::info(&format!(
            "messages_for_provider (session): returning {} messages (user={}, assistant={})",
            messages.len(),
            user_count,
            assistant_count,
        ));
        (messages, None)
    }

    fn record_client_cache_request(&mut self, messages: &[Message]) {
        if !self.should_track_client_cache() {
            return;
        }

        let fast_snapshot =
            if !self.provider.supports_compaction() && self.session.compaction.is_none() {
                let previous_count = self.cache_tracker.previous_message_count();
                let prefix_hashes = self.session.provider_message_prefix_hashes();
                let current_count = prefix_hashes.len();
                let current_full_hash = prefix_hashes.last().copied();
                let prefix_hash_at_previous_count =
                    if previous_count == 0 || previous_count > current_count {
                        None
                    } else {
                        Some(prefix_hashes[previous_count - 1])
                    };
                Some((
                    current_count,
                    prefix_hash_at_previous_count,
                    current_full_hash,
                ))
            } else {
                None
            };

        let violation =
            if let Some((current_count, prefix_hash_at_previous_count, current_full_hash)) =
                fast_snapshot
            {
                self.cache_tracker.record_prefix_hash_snapshot(
                    current_count,
                    prefix_hash_at_previous_count,
                    current_full_hash,
                )
            } else {
                self.cache_tracker.record_request(messages)
            };

        if let Some(violation) = violation {
            logging::warn(&format!(
                "CLIENT_CACHE_VIOLATION: {} | turn={} messages={}",
                violation.reason, violation.turn, violation.message_count
            ));
        }
    }

    fn repair_missing_tool_outputs(&mut self) -> usize {
        if self.tool_output_scan_index > self.session.messages.len() {
            self.reset_tool_output_tracking();
        }

        let scan_start = self.tool_output_scan_index;
        let mut new_result_ids = Vec::new();
        let mut assistant_tool_uses: Vec<(usize, Vec<String>)> = Vec::new();

        for (index, msg) in self.session.messages.iter().enumerate().skip(scan_start) {
            match msg.role {
                Role::User => {
                    for block in &msg.content {
                        if let ContentBlock::ToolResult { tool_use_id, .. } = block {
                            new_result_ids.push(tool_use_id.clone());
                        }
                    }
                }
                Role::Assistant => {
                    let tool_uses = msg
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    if !tool_uses.is_empty() {
                        assistant_tool_uses.push((index, tool_uses));
                    }
                }
            }
        }

        self.tool_result_ids.extend(new_result_ids);

        let mut missing_repairs: Vec<(usize, Vec<String>)> = Vec::new();
        for (index, tool_uses) in assistant_tool_uses {
            let mut missing_for_message = Vec::new();
            for id in tool_uses {
                self.tool_call_ids.insert(id.clone());
                if !self.tool_result_ids.contains(&id) {
                    missing_for_message.push(id);
                }
            }
            if !missing_for_message.is_empty() {
                missing_repairs.push((index, missing_for_message));
            }
        }

        self.tool_output_scan_index = self.session.messages.len();

        let mut repaired = 0usize;
        let mut inserted = 0usize;
        for (index, missing_for_message) in missing_repairs {
            for (offset, id) in missing_for_message.iter().enumerate() {
                let tool_block = ContentBlock::ToolResult {
                    tool_use_id: id.clone(),
                    content: TOOL_OUTPUT_MISSING_TEXT.to_string(),
                    is_error: Some(true),
                };
                let stored_message = StoredMessage {
                    id: id::new_id(),
                    role: Role::User,
                    content: vec![tool_block],
                    display_role: None,
                    timestamp: Some(chrono::Utc::now()),
                    tool_duration_ms: None,
                    token_usage: None,
                };
                self.session
                    .insert_message(index + 1 + inserted + offset, stored_message);
                self.tool_result_ids.insert(id.clone());
                repaired += 1;
            }
            inserted += missing_for_message.len();
        }

        self.tool_output_scan_index = self.session.messages.len();

        if repaired > 0 {
            self.persist_session_best_effort("missing tool-output repair");
            self.cache_tracker.reset();
            self.locked_tools = None;
        }

        repaired
    }

    fn reset_tool_output_tracking(&mut self) {
        self.tool_call_ids.clear();
        self.tool_result_ids.clear();
        self.tool_output_scan_index = 0;
    }

    pub fn session_id(&self) -> &str {
        &self.session.id
    }

    /// Mark this agent session as closed and persist it.
    pub fn mark_closed(&mut self) {
        crate::telemetry::end_session_with_reason(
            self.provider.name(),
            &self.provider.model(),
            crate::telemetry::SessionEndReason::NormalExit,
        );
        self.persist_soft_interrupt_snapshot();
        self.session.mark_closed();
        if !self.session.messages.is_empty() {
            self.persist_session_best_effort("session close state");
        }
    }

    pub fn mark_crashed(&mut self, message: Option<String>) {
        crate::telemetry::record_crash(
            self.provider.name(),
            &self.provider.model(),
            crate::telemetry::SessionEndReason::Unknown,
        );
        self.persist_soft_interrupt_snapshot();
        self.session.mark_crashed(message);
        if !self.session.messages.is_empty() {
            self.persist_session_best_effort("session crash state");
        }
    }

    /// Get the last token usage from the most recent API request
    pub fn last_usage(&self) -> &TokenUsage {
        &self.last_usage
    }

    // ===== [一致性保证] 文件编辑快照与回滚 =====

    /// 在编辑文件前调用，保存文件原始内容快照
    pub async fn snapshot_file(&mut self, path: &std::path::Path) {
        if let Ok(content) = tokio::fs::read_to_string(path).await {
            self.file_snapshots.push((path.to_path_buf(), content));
            // 最多保留 10 个快照
            while self.file_snapshots.len() > 10 {
                self.file_snapshots.remove(0);
            }
        }
    }

    /// 撤销最近一次文件编辑 (恢复到快照)
    pub async fn undo_last_edit(&mut self) -> Option<String> {
        let (path, content) = self.file_snapshots.pop()?;
        match tokio::fs::write(&path, &content).await {
            Ok(_) => Some(format!("Reverted {}", path.display())),
            Err(e) => Some(format!("Failed to revert {}: {}", path.display(), e)),
        }
    }

    /// 验证最近编辑的文件是否与其他文件保持一致
    /// 返回警告列表
    pub async fn verify_edit_consistency(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.recent_edit_files.len() < 2 {
            return warnings;
        }

        // 检查所有编辑的文件是否存在
        for file in &self.recent_edit_files {
            let path = std::path::Path::new(file);
            if !path.exists() {
                warnings.push(format!("File '{}' was marked as edited but no longer exists", file));
            }
        }

        // 检查文件之间的 import 一致性 (简单文本匹配)
        let files: Vec<_> = self.recent_edit_files.iter().filter_map(|f| {
            let path = std::path::Path::new(f);
            std::fs::read_to_string(path).ok().map(|c| (f.clone(), c))
        }).collect();

        for (i, (file_a, content_a)) in files.iter().enumerate() {
            for (file_b, _) in files.iter().skip(i + 1) {
                // 检查文件A是否引用了文件B中定义的符号
                let basename_b = std::path::Path::new(file_b)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                if content_a.contains(basename_b) {
                    warnings.push(format!(
                        "'{}' references '{}' — verify types/interfaces match",
                        file_a, basename_b
                    ));
                }
            }
        }

        warnings
    }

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
                    ContentBlock::OpenAICompaction { .. } => {
                        md.push_str("[OpenAI native compaction]\n\n");
                    }
                }
            }
        }
        md
    }
}

#[cfg(test)]
#[path = "agent_tests.rs"]
mod tests;
