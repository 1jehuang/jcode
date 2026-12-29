#![cfg_attr(test, allow(clippy::await_holding_lock))]

#[cfg(test)]
mod cache_monitor_tests;
mod compaction;
mod conversation_reset;
mod environment;
mod idle_hibernation;
mod inline_tail;
mod interrupts;
mod messages;
mod mobile_receipts;
pub(crate) use mobile_receipts::MobileReceipts;
#[cfg(test)]
mod model_usage_tests;
mod prompting;
mod provider;
mod response_recovery;
mod runtime_recovery;
mod status;
mod streaming;
#[cfg(test)]
mod swarm_reminder_tests;
mod tool_snapshot;
mod tool_transcript;
use tool_snapshot::ToolSnapshot;
pub use tool_snapshot::enable_daemon_tool_sharing;
mod tools;
mod turn_execution;
mod turn_loops;
mod turn_ownership;
pub(crate) use turn_ownership::{
    RuntimeMutationLease, TurnLease, TurnObserver, TurnPublicationPin,
};
mod turn_streaming_mpsc;
pub use tools::tool_error_result;
pub use turn_streaming_mpsc::{JCODE_NATIVE_TOOLS, take_relayed_round};
mod utils;
use self::streaming::{send_stream_keepalive_mpsc, stream_keepalive_ticker};
use self::tools::{
    cap_sdk_tool_content_for_history, cap_tool_output_for_history, print_tool_summary,
    tool_output_side_pane_images, tool_output_to_content_blocks,
};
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
use crate::provider::{NativeToolResult, Provider, ProviderRuntimeState};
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
use tokio::sync::mpsc;

use interrupts::{NoToolCallOutcome, PostToolInterruptOutcome};
pub use jcode_agent_runtime::{
    BackgroundToolSignal, GracefulShutdownSignal, InterruptSignal, SoftInterruptMessage,
    SoftInterruptQueue, SoftInterruptSource, StreamError,
};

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

mod cache_request;
use cache_request::kv_cache_request_event;

mod cache_monitor;

#[path = "agent/stream_lifecycle.rs"]
mod stream_lifecycle;
use stream_lifecycle::log_agent_provider_stream_lifecycle;

/// Token usage from the last API request
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing: Option<crate::protocol::UsagePricingStatus>,
}

#[derive(Debug, Clone)]
struct RewindUndoSnapshot {
    messages: Vec<StoredMessage>,
    provider_session_id: Option<String>,
    session_provider_session_id: Option<String>,
    visible_message_count: usize,
}

/// Runtime-only. Never retain an error, prompt, task output or credential.
struct ElapsedReviewDenial {
    scope: [u8; 32],
    at: tokio::time::Instant,
}

pub struct Agent {
    turn_ownership: turn_ownership::TurnOwnership,
    /// Only this runtime's idle receipt checks can borrow its reopen watcher.
    /// The last viewer leaving must still release the hosted reservation.
    pub(crate) hosted_watch: std::sync::Weak<crate::serverless_client::continuity::RecoverySlot>,
    provider: Arc<dyn Provider>,
    registry: Registry,
    skills: Arc<SkillRegistry>,
    session: Session,
    auto_poke_guard: crate::todo::AutoPokeGuard,
    elapsed_review_denial: Option<ElapsedReviewDenial>,
    active_skill: Option<String>,
    allowed_tools: Option<HashSet<String>>,
    disabled_tools: HashSet<String>,
    /// Generation-scoped ownership of this Agent's global tool-policy entry.
    _tool_policy_registration: crate::tool::SessionToolPolicyRegistration,
    /// MCP top-level definition exposure policy captured when the session starts.
    mcp_tools_mode: crate::config::McpToolsMode,
    /// Provider-specific session ID for conversation resume (e.g., Claude Code CLI session)
    provider_session_id: Option<String>,
    /// Last upstream provider (OpenRouter) observed for this session
    last_upstream_provider: Option<String>,
    /// Last observed transport/connection type for this session
    last_connection_type: Option<String>,
    /// Last provider-supplied human-readable transport detail for this session
    last_status_detail: Option<String>,
    /// Pending swarm alerts to inject into the next turn
    pending_alerts: Vec<String>,
    /// Tool call ids observed in the current session transcript.
    tool_call_ids: HashSet<String>,
    /// Tool result ids observed in the current session transcript.
    tool_result_ids: HashSet<String>,
    /// Number of stored session messages already indexed for missing tool-output repair.
    tool_output_scan_index: usize,
    /// Soft interrupt queue: messages to inject at next safe point without cancelling
    /// Uses std::sync::Mutex so it can be accessed without async, even while agent is processing
    soft_interrupt_queue: SoftInterruptQueue,
    /// Signal from client to move the currently executing tool to background
    background_tool_signal: InterruptSignal,
    /// Signal to gracefully stop generation (checkpoint partial response and exit)
    graceful_shutdown: InterruptSignal,
    /// Client-side cache tracking for detecting append-only violations
    cache_tracker: CacheTracker,
    /// Classifies provider-reported KV cache misses for every client.
    kv_cache_monitor: crate::kv_cache_monitor::KvCacheMonitor,
    /// Last token usage from API request (for debug socket queries)
    last_usage: TokenUsage,
    /// Only published daemon sessions need live receipt observations.
    mobile_receipts: std::sync::OnceLock<MobileReceipts>,
    /// Locked tool list: once the first API request is sent, freeze the tool list
    /// to avoid cache invalidation when MCP tools arrive asynchronously.
    /// Cleared on compaction/reset.
    locked_tools: Option<ToolSnapshot>,
    /// One-shot guard for the async MCP-registration race (#206).
    ///
    /// MCP servers connect on a background task and register `mcp__*` tools
    /// seconds after the session starts (we deliberately do NOT block the first
    /// turn on MCP connection, so the user can talk to the agent immediately).
    /// The first turn therefore locks a snapshot without MCP tools. We allow
    /// exactly one rebuild to pick them up — an intentional, one-time provider
    /// prompt-cache miss. Once that rebuild happens (or we confirm there are no
    /// MCP tools to wait for), this is set so the per-turn registry scan stops.
    /// Reset whenever the tool list is intentionally unlocked.
    mcp_late_register_resolved: bool,
    /// Before/after token counts from the last context-limit auto-recovery,
    /// consumed when the turn loop announces the compaction to clients.
    last_recovery_compaction: Option<(u64, u64, usize)>,
    /// Whether `locked_tools` was built for provider-native deferred MCP
    /// loading. A mid-session model/provider switch can change that
    /// capability; the snapshot must then be rebuilt, or the new provider
    /// would get a surface built for the other path (for example
    /// `mcp_search` without `mcp_call` or any MCP tools).
    locked_tools_native_deferred: bool,
    /// MCP tools already described to the model, either in the locked tool
    /// snapshot or by a late-tool transcript announcement.
    announced_mcp_tools: HashSet<String>,
    /// Transcript index already scanned for MCP tools described there.
    announced_mcp_scan_index: usize,
    /// AGENTS.md is session bootstrap input. Keep the captured text stable so
    /// tool writes do not mutate the provider's cacheable prefix mid-session.
    agents_md_snapshot: (Option<String>, crate::prompt::ContextInfo),
    /// The "Available Skills" system-prompt section is session bootstrap input
    /// too. Installing a skill mid-session must not rewrite the cached system
    /// prefix (that forces a KV cache miss on everything after it), so the
    /// list is frozen here and later installs are announced in the transcript.
    prompt_skills_snapshot: Vec<crate::prompt::SkillInfo>,
    /// Skill names already described to the model, either in the frozen
    /// system-prompt list or by a late-skill transcript announcement.
    announced_skills: HashSet<String>,
    /// Transcript index already scanned for late-skill announcements.
    announced_skills_scan_index: usize,
    /// Whether memory features are enabled for this session
    memory_enabled: bool,
    /// One-step undo snapshot captured before the most recent rewind.
    rewind_undo_snapshot: Option<RewindUndoSnapshot>,
    /// Channel for tools to request stdin input from the user
    stdin_request_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::tool::StdinInputRequest>>,
    /// Canonical reducer-backed view of runtime provider/model selection.
    provider_runtime_state: ProviderRuntimeState,
    /// When true, this session is an inline swarm worker: stream a throttled
    /// output tail to the global bus so the coordinator's inline gallery can
    /// render a live viewport. Off for normal sessions to avoid bus traffic.
    inline_output_tap: bool,
    /// Rolling activity tail (text + tool markers) for the inline output tap.
    /// Persists across turns so the coordinator's viewport never blanks at
    /// turn boundaries or freezes during long tool calls.
    inline_tail: inline_tail::InlineTailBuffer,
    /// Prevent duplicate content uploads when shutdown/finalization is invoked
    /// more than once for the same in-memory agent.
    transcript_telemetry_sent: bool,
    /// A provisional Agent defers the process-level telemetry session until it
    /// commits. Reload reconnects replace it with the resumed session first, so
    /// it never begins or ends one (that was a phantom zero-turn session plus
    /// sync file I/O on every reconnect's accept path).
    telemetry_session_deferred: bool,
    /// Whether reasoning effort was explicitly chosen by the user or restored from a saved session.
    reasoning_effort_user_override: bool,
    /// Whether the Jarvis default reasoning effort (`none`) has already been applied to this session.
    jarvis_default_effort_applied: bool,
    /// Per-turn gateway policy. Never stored in the conversation or given to children.
    pub(crate) hosted_jarvis: Option<jcode_serverless::gateway::JarvisMode>,
    /// One logical runtime session, independent of the process-global legacy
    /// telemetry slot and of any TUI clients viewing this agent.
    concurrency_session: Option<crate::telemetry::ConcurrencySession>,
    /// Per-checkpoint cache so anchor facts are injected at most once.
    graph_readback: GraphReadbackState,
}

/// Persist one extraction and merge it with facts routed at earlier checkpoints.
fn persist_engineering_episode(session_id: &str, working_dir: Option<&str>, messages: &[Message]) {
    if !crate::config::config().agents.memory_engineering_graph {
        return;
    }
    let extraction = jcode_base::engineering_episode::extract_engineering_episode(
        session_id,
        messages,
        working_dir,
    );
    if !extraction.warnings.is_empty() {
        logging::warn(&format!(
            "Engineering episode extraction for session {} produced {} warning(s)",
            session_id,
            extraction.warnings.len()
        ));
    }
    let store = match jcode_base::engineering_store::EngineeringStore::open_default() {
        Ok(store) => store,
        Err(err) => {
            logging::warn(&format!(
                "Failed to open engineering graph store for session {}: {}",
                session_id, err
            ));
            return;
        }
    };
    let graph = match store.load_graph(session_id) {
        Ok(Some(mut existing)) => {
            existing.merge(&extraction.graph);
            existing
        }
        Ok(None) => extraction.graph,
        Err(err) => {
            logging::warn(&format!(
                "Failed to load existing engineering graph for session {}: {}",
                session_id, err
            ));
            return;
        }
    };
    if let Err(err) = store.save_graph(session_id, working_dir, &graph) {
        logging::warn(&format!(
            "Failed to persist engineering episode for session {}: {}",
            session_id, err
        ));
    }
}

/// Persist explicit user-stated domain facts before compaction rewrites them.
fn persist_domain_facts(session_id: &str, messages: &[Message]) {
    let extraction = jcode_base::domain_facts::extract_domain_facts(session_id, messages);
    if extraction.facts.is_empty() {
        return;
    }
    let manager = crate::memory::MemoryManager::new();
    match manager.record_domain_facts(&extraction.facts) {
        Ok(inserted) => logging::info(&format!(
            "Routed {} domain fact(s) before compaction for session {} ({} new)",
            extraction.facts.len(),
            session_id,
            inserted
        )),
        Err(err) => logging::warn(&format!(
            "Failed to persist domain facts for session {}: {}",
            session_id, err
        )),
    }
}

/// Route facts into the graph before compaction rewrites provider history.
/// Anchors rendered into the checkpoint only resolve if this runs while the
/// messages being summarized are still available.
fn maybe_persist_engineering_episode_before_compaction(
    manager: &crate::compaction::CompactionManager,
    session_id: &str,
    working_dir: Option<&str>,
    messages: &[Message],
) {
    if manager.is_compacting() {
        return;
    }
    let usage = manager.context_usage_with(messages);
    if !manager.should_compact_with(messages) && usage < crate::compaction::CRITICAL_THRESHOLD {
        return;
    }
    logging::info(&format!(
        "Routing engineering facts before compaction for session {} (usage={:.1}%)",
        session_id,
        usage * 100.0
    ));
    persist_engineering_episode(session_id, working_dir, messages);
    persist_domain_facts(session_id, messages);
}

/// Tracks which checkpoint generation and anchors were already injected.
#[derive(Default)]
struct GraphReadbackState {
    summary_hash: u64,
    injected: std::collections::HashSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CheckpointAnchor {
    id: String,
    class: String,
    summary: String,
}

/// Parse `- `id` | class | summary` lines from a graph memory checkpoint.
fn parse_checkpoint_anchor_lines(text: &str) -> Vec<CheckpointAnchor> {
    let mut anchors = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("- `") else {
            continue;
        };
        let Some((id, rest)) = rest.split_once('`') else {
            continue;
        };
        let rest = rest.trim().strip_prefix('|').unwrap_or(rest.trim());
        let mut parts = rest.split('|').map(str::trim);
        let class = parts.next().unwrap_or_default();
        let summary = parts.next().unwrap_or_default();
        if id.trim().is_empty() {
            continue;
        }
        anchors.push(CheckpointAnchor {
            id: id.trim().to_string(),
            class: class.to_string(),
            summary: summary.to_string(),
        });
    }
    anchors
}

fn select_checkpoint_anchors(
    anchors: &[CheckpointAnchor],
    user_text: &str,
    injected: &std::collections::HashSet<String>,
    limit: usize,
) -> Vec<CheckpointAnchor> {
    let lower = user_text.to_lowercase();
    let mut selected = Vec::new();
    for anchor in anchors {
        if selected.len() >= limit {
            break;
        }
        if injected.contains(&anchor.id) || !anchor_matches(anchor, user_text, &lower) {
            continue;
        }
        selected.push(anchor.clone());
    }
    selected
}

fn anchor_matches(anchor: &CheckpointAnchor, text: &str, lower: &str) -> bool {
    if text.contains(&anchor.id) {
        return true;
    }
    match anchor.class.to_ascii_lowercase().as_str() {
        "file" => {
            let name = anchor
                .summary
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&anchor.summary);
            name.chars().count() >= 6 && name.contains('.') && lower.contains(&name.to_lowercase())
        }
        "error" => anchor
            .summary
            .split_whitespace()
            .next()
            .filter(|code| code.len() >= 4)
            .is_some_and(|code| lower.contains(&code.to_lowercase())),
        "command" => {
            let prefix = anchor
                .summary
                .split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(" ");
            prefix.len() >= 6 && lower.contains(&prefix.to_lowercase())
        }
        _ => anchor.summary.len() >= 12 && lower.contains(&anchor.summary.to_lowercase()),
    }
}

fn latest_stored_user_text(messages: &[jcode_session_types::StoredMessage]) -> Option<String> {
    for message in messages.iter().rev() {
        if message.role != Role::User {
            continue;
        }
        let text = message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    None
}

fn checkpoint_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn normalize_fact_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A checkpoint anchor summary may be a truncation of the L1 entity name. Only
/// a non-prefix difference counts as a contradiction.
fn checkpoint_conflicts(checkpoint: &str, l1: &str) -> bool {
    let checkpoint = normalize_fact_text(checkpoint);
    let l1 = normalize_fact_text(l1);
    !checkpoint.is_empty()
        && !l1.is_empty()
        && checkpoint != l1
        && !checkpoint.starts_with(&l1)
        && !l1.starts_with(&checkpoint)
}

/// Build a compact L1 readback block for anchors referenced by the latest user
/// message. Runs only after a checkpoint exists and only once per anchor.
fn build_graph_readback(session: &Session, state: &mut GraphReadbackState) -> Option<String> {
    let summary_text = session.compaction.as_ref()?.summary_text.as_str();
    if summary_text.trim().is_empty() {
        return None;
    }
    let summary_hash = checkpoint_hash(summary_text);
    if summary_hash != state.summary_hash {
        state.summary_hash = summary_hash;
        state.injected.clear();
    }
    let user_text = latest_stored_user_text(&session.messages)?;
    let anchors = parse_checkpoint_anchor_lines(summary_text);
    let selected = select_checkpoint_anchors(&anchors, &user_text, &state.injected, 3);
    if selected.is_empty() {
        return None;
    }
    let store = jcode_base::engineering_store::EngineeringStore::open_default().ok()?;
    let graph = store.load_graph(&session.id).ok().flatten()?;
    let mut out = String::from("## Graph Memory Readback (L1)\n\n");
    let mut rendered = 0usize;
    for anchor in selected {
        let Some(entity) = graph.entities.get(&anchor.id) else {
            continue;
        };
        out.push_str(&format!("- `{}` ({})\n", entity.id, entity.class));
        let name = entity.name.trim();
        if !name.is_empty() && name != entity.id {
            out.push_str(&format!("  fact: {name}\n"));
        }
        if checkpoint_conflicts(&anchor.summary, name) {
            logging::warn(&format!(
                "Checkpoint readback conflict for session {} anchor {}: checkpoint={:?} L1={:?}",
                session.id, anchor.id, anchor.summary, name
            ));
            out.push_str(&format!(
                "  conflict: checkpoint={:?}; L1={:?} (L1 wins)\n",
                truncate_readback_text(&anchor.summary, 80),
                truncate_readback_text(name, 80)
            ));
        }
        let mut edges = 0usize;
        for relation in graph.relations.values() {
            if relation.from == anchor.id || relation.to == anchor.id {
                out.push_str(&format!(
                    "  - `{}` -{}-> `{}`\n",
                    relation.from, relation.relation, relation.to
                ));
                edges += 1;
                if edges >= 4 {
                    break;
                }
            }
        }
        state.injected.insert(anchor.id);
        rendered += 1;
    }
    if rendered == 0 { None } else { Some(out) }
}

fn truncate_readback_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

/// Append the readback to the latest user text block so the provider sees it in
/// the same turn without rewriting the checkpoint or splitting tool pairs.
fn inject_graph_readback(messages: &mut [Message], readback: &str) -> bool {
    let Some(message) = messages.iter_mut().rev().find(|message| {
        message.role == Role::User
            && message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Text { .. }))
    }) else {
        return false;
    };
    message.content.push(ContentBlock::Text {
        text: format!("<system-reminder>\n{readback}</system-reminder>"),
        cache_control: None,
    });
    true
}

impl Agent {
    fn elapsed_review_scope(&self, task_id: &str) -> Option<[u8; 32]> {
        use sha2::{Digest, Sha256};
        let tail = self.session.messages.last()?;
        if self.provider.name() != "serverless"
            || task_id.is_empty()
            || tail.id.is_empty()
            || tail.role != Role::User
            || tail.display_role != Some(StoredDisplayRole::System)
        {
            return None;
        }
        // A later turn, a changed transcript (including rewind), a route selection
        // or renewed credentials must allow another independent review.
        let mut hash = Sha256::new();
        for id in [self.session.id.as_str(), task_id, tail.id.as_str()] {
            hash.update((id.len() as u64).to_le_bytes());
            hash.update(id);
        }
        hash.update(self.server_turn_observer().snapshot().0.to_le_bytes());
        hash.update(self.provider_model_selection_generation().to_le_bytes());
        hash.update(crate::auth::auth_status_generation().to_le_bytes());
        Some(hash.finalize().into())
    }

    pub(crate) fn record_elapsed_review_denial(&mut self, task_id: &str, initial_auth: u64) {
        // Auth can change outside the agent lock. Compare *after* computing
        // the scope so an intervening login cannot inherit an old rejection.
        if let Some(scope) = self.elapsed_review_scope(task_id)
            && crate::auth::auth_status_generation() == initial_auth
        {
            self.elapsed_review_denial = Some(ElapsedReviewDenial {
                scope,
                at: tokio::time::Instant::now(),
            });
        }
    }

    pub(crate) fn elapsed_review_denied(&self, task_id: &str) -> bool {
        // Another device may have repaired the hosted login without notifying us.
        const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
        self.elapsed_review_denial.as_ref().is_some_and(|denial| {
            denial.at.elapsed() < MAX_AGE
                && self.pending_alerts.is_empty()
                && !self.has_soft_interrupts()
                && self.elapsed_review_scope(task_id) == Some(denial.scope)
        })
    }

    pub(crate) fn server_turn_observer(&self) -> TurnObserver {
        self.turn_ownership.observer()
    }

    pub(crate) fn claim_runtime_mutation(&self) -> Result<RuntimeMutationLease> {
        self.turn_ownership.claim_mutation()
    }

    pub(crate) fn claim_server_turn(&self) -> Result<TurnLease> {
        let hosted =
            crate::serverless_client::continuity::admit(&self.session, self.provider.name())?;
        let mut lease = self.turn_ownership.claim()?;
        lease.hosted = hosted;
        Ok(lease)
    }

    pub(crate) fn validate_server_turn(&self, lease: &TurnLease) -> Result<()> {
        self.turn_ownership.validate(lease)
    }

    fn refresh_agents_md_snapshot(&mut self) {
        let working_dir = self
            .session
            .working_dir
            .as_deref()
            .map(std::path::Path::new);
        self.agents_md_snapshot = crate::prompt::load_agents_md_files_from_dir(working_dir);
        self.refresh_prompt_skills_snapshot();
    }

    /// Re-capture the frozen skills list. Only called at session boundaries
    /// (new/restored session, working directory change), never mid-turn.
    fn refresh_prompt_skills_snapshot(&mut self) {
        self.prompt_skills_snapshot = self.current_prompt_skill_infos();
        self.announced_skills = self
            .prompt_skills_snapshot
            .iter()
            .map(|skill| skill.name.clone())
            .collect();
        self.announced_skills_scan_index = 0;
    }

    fn current_prompt_skill_infos(&self) -> Vec<crate::prompt::SkillInfo> {
        self.current_skills_snapshot()
            .list()
            .iter()
            .map(|skill| crate::prompt::SkillInfo {
                name: skill.name.clone(),
                description: skill.description.clone(),
            })
            .collect()
    }

    fn should_track_client_cache(&self) -> bool {
        jcode_env::var("JCODE_TRACK_CLIENT_CACHE").is_ok_and(|value| {
            let value = value.trim();
            !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
        })
    }

    fn build_base(
        provider: Arc<dyn Provider>,
        registry: Registry,
        session: Session,
        allowed_tools: Option<HashSet<String>>,
        disabled_tools: HashSet<String>,
    ) -> Self {
        let t = Instant::now();
        provider.set_session_id(&session.id);
        let skills = SkillRegistry::shared_snapshot();
        let skills_ms = t.elapsed().as_millis();
        let tool_config = &crate::config::config().tools;
        let working_dir = session.working_dir.as_deref().map(std::path::Path::new);
        let t = Instant::now();
        let agents_md_snapshot = crate::prompt::load_agents_md_files_from_dir(working_dir);
        let agents_md_ms = t.elapsed().as_millis();
        let initial_provider_model = provider.model();
        let tool_policy_registration = crate::tool::register_session_tool_policy(
            &session.id,
            allowed_tools.clone(),
            disabled_tools.clone(),
        );
        crate::tool::install_creation_ceiling(&session.id, session.tool_allowlist.as_deref());
        let mut agent = Self {
            turn_ownership: Default::default(),
            hosted_watch: Default::default(),
            provider,
            registry,
            skills,
            session,
            auto_poke_guard: Default::default(),
            elapsed_review_denial: None,
            active_skill: None,
            allowed_tools,
            disabled_tools,
            _tool_policy_registration: tool_policy_registration,
            mcp_tools_mode: tool_config.mcp_tools,
            provider_session_id: None,
            last_upstream_provider: None,
            last_connection_type: None,
            last_status_detail: None,
            pending_alerts: Vec::new(),
            tool_call_ids: HashSet::new(),
            tool_result_ids: HashSet::new(),
            tool_output_scan_index: 0,
            soft_interrupt_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            background_tool_signal: InterruptSignal::new(),
            graceful_shutdown: InterruptSignal::new(),
            cache_tracker: CacheTracker::new(),
            kv_cache_monitor: Default::default(),
            last_usage: TokenUsage::default(),
            mobile_receipts: Default::default(),
            locked_tools: None,
            mcp_late_register_resolved: false,
            last_recovery_compaction: None,
            locked_tools_native_deferred: false,
            announced_mcp_tools: HashSet::new(),
            announced_mcp_scan_index: 0,
            agents_md_snapshot,
            prompt_skills_snapshot: Vec::new(),
            announced_skills: HashSet::new(),
            announced_skills_scan_index: 0,
            memory_enabled: crate::config::config().features.memory,
            rewind_undo_snapshot: None,
            stdin_request_tx: None,
            provider_runtime_state: ProviderRuntimeState::observed(initial_provider_model),
            inline_output_tap: false,
            inline_tail: inline_tail::InlineTailBuffer::default(),
            transcript_telemetry_sent: false,
            telemetry_session_deferred: false,
            reasoning_effort_user_override: false,
            jarvis_default_effort_applied: false,
            hosted_jarvis: None,
            concurrency_session: None,
            graph_readback: GraphReadbackState::default(),
        };
        let t = Instant::now();
        agent.refresh_prompt_skills_snapshot();
        logging::info(&format!(
            "[TIMING] agent build_base: skills={skills_ms}ms, agents_md={agents_md_ms}ms, prompt_skills={}ms",
            t.elapsed().as_millis()
        ));
        agent
    }

    fn current_skills_snapshot(&self) -> Arc<SkillRegistry> {
        // Global skills come from the process-wide shared registry; the
        // project-local overlay is composed fresh from this session's
        // workspace root so per-repo skills are session-scoped, immediately
        // visible, and never leak across sessions (issue #457).
        let global = self
            .registry
            .skills()
            .try_read()
            .map(|skills| Arc::new(skills.clone()))
            .unwrap_or_else(|_| self.skills.clone());
        let working_dir = self
            .session
            .working_dir
            .as_deref()
            .map(std::path::Path::new);
        Arc::new(SkillRegistry::effective_for_working_dir(
            &global,
            working_dir,
        ))
    }

    pub fn available_skill_names(&self) -> Vec<String> {
        self.current_skills_snapshot()
            .list()
            .iter()
            .map(|skill| skill.name.clone())
            .collect()
    }

    pub fn new(provider: Arc<dyn Provider>, registry: Registry) -> Self {
        Self::new_with_initial_working_dir(provider, registry, None)
    }

    pub(crate) fn new_with_initial_working_dir(
        provider: Arc<dyn Provider>,
        registry: Registry,
        working_dir: Option<&str>,
    ) -> Self {
        Self::new_with_initial_ownership(provider, registry, working_dir, None, true)
    }

    /// A connection may only be a viewer attaching to an existing Agent.
    /// Do not count its provisional session before that choice is resolved.
    pub(crate) fn new_provisional_with_initial_working_dir(
        provider: Arc<dyn Provider>,
        registry: Registry,
        working_dir: Option<&str>,
    ) -> Self {
        Self::new_with_initial_ownership(provider, registry, working_dir, None, false)
    }

    pub(crate) fn new_with_parent_and_initial_working_dir(
        provider: Arc<dyn Provider>,
        registry: Registry,
        working_dir: Option<&str>,
        parent_id: Option<String>,
    ) -> Self {
        Self::new_with_initial_ownership(provider, registry, working_dir, parent_id, true)
    }

    fn new_with_initial_ownership(
        provider: Arc<dyn Provider>,
        registry: Registry,
        working_dir: Option<&str>,
        parent_id: Option<String>,
        track_concurrency: bool,
    ) -> Self {
        let start = Instant::now();
        let mut marks: Vec<(&'static str, u128)> = Vec::with_capacity(10);
        let mut lap = Instant::now();
        let mut mark = |name: &'static str, lap: &mut Instant| {
            marks.push((name, lap.elapsed().as_millis()));
            *lap = Instant::now();
        };
        let tool_selection = crate::config::config().tools.selection();
        let mut session = Session::create(parent_id, None);
        if let Some(working_dir) = working_dir {
            session.working_dir = Some(working_dir.to_string());
        }
        mark("session", &mut lap);
        let mut agent = Self::build_base(
            provider,
            registry,
            session,
            tool_selection.allowed_tools,
            tool_selection.disabled_tools,
        );
        mark("build_base", &mut lap);
        // activate_concurrency_tracking writes the presence markers when the
        // session is committed. A provisional agent replaced by a resumed
        // session never touches the marker files.
        agent.session.mark_active_unregistered();
        mark("mark_active", &mut lap);
        agent.session.model = Some(agent.provider_model());
        agent.session.provider_key = agent.provider_key_for_new_session();
        agent.session.capture_route(agent.provider.as_ref());
        agent.reconcile_explicit_provider_pin_route();
        mark("provider", &mut lap);
        // A provisional Agent is usually replaced by a resumed session (every
        // reconnect after a reload), so do not fork the git/hardware probes
        // for its context message until it actually becomes the session.
        if track_concurrency {
            agent.session.ensure_initial_session_context_message();
        }
        mark("context_msg", &mut lap);
        agent.seed_compaction_from_session();
        mark("compaction", &mut lap);
        agent.log_env_snapshot("create");
        mark("env_snapshot", &mut lap);
        agent.fire_session_lifecycle_hook("session_start", "create");
        if track_concurrency {
            agent.activate_concurrency_tracking();
        }
        mark("hooks_concurrency", &mut lap);
        let breakdown = marks
            .iter()
            .map(|(name, ms)| format!("{name}={ms}ms"))
            .collect::<Vec<_>>()
            .join(", ");
        logging::info(&format!("[TIMING] agent_new breakdown: {breakdown}"));
        let setup_ms = start.elapsed().as_millis();
        let telemetry_start = Instant::now();
        if track_concurrency {
            agent.begin_telemetry_session();
        } else {
            agent.telemetry_session_deferred = true;
        }
        logging::info(&format!(
            "[TIMING] agent_new: setup={}ms, telemetry={}ms, total={}ms",
            setup_ms,
            telemetry_start.elapsed().as_millis(),
            start.elapsed().as_millis(),
        ));
        agent
    }

    pub fn new_with_session(
        provider: Arc<dyn Provider>,
        registry: Registry,
        session: Session,
        allowed_tools: Option<HashSet<String>>,
    ) -> Self {
        let tool_selection = if let Some(allowed_tools) = allowed_tools {
            crate::config::ToolSelection {
                allowed_tools: Some(allowed_tools),
                disabled_tools: HashSet::new(),
            }
        } else {
            crate::config::config().tools.selection()
        };
        let mut agent = Self::build_base(
            provider,
            registry,
            session,
            tool_selection.allowed_tools,
            tool_selection.disabled_tools,
        );
        // begin_concurrency_tracking below writes the presence markers.
        agent.session.mark_active_unregistered();
        if agent.session.provider_key.is_none() {
            agent.session.provider_key = agent.provider_key_for_new_session();
        }
        agent.restore_session_model_from_session();
        agent.restore_reasoning_effort_from_session();
        agent.session.ensure_initial_session_context_message();
        agent.sync_memory_dedup_state_from_session();
        agent.seed_compaction_from_session();
        agent.log_env_snapshot("attach");
        agent.fire_session_lifecycle_hook("session_start", "attach");
        agent.begin_concurrency_tracking();
        crate::telemetry::begin_session_with_parent(
            agent.provider.name(),
            &agent.provider.model(),
            agent.session.parent_id.clone(),
            false,
        );
        agent
    }

    fn seed_compaction_from_session(&mut self) {
        logging::info(&format!(
            "seed_compaction_from_session: session has {} messages",
            self.session.messages.len()
        ));
        let compaction = self.registry.compaction();
        let mut manager = match compaction.try_write() {
            Ok(manager) => manager,
            Err(_) => {
                logging::warn(
                    "seed_compaction_from_session: compaction lock unavailable, skipping restore",
                );
                return;
            }
        };
        manager.reset();
        manager.set_context_cap_override(self.session.context_cap);
        let budget = self.provider.context_window();
        manager.set_budget_for_provider(budget, self.provider.name());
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
            self.session.compaction = state.map(Arc::new);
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

    fn memory_injection_message(memory: &crate::memory::PendingMemory) -> Message {
        Message::user(&format!(
            "<system-reminder>\n{}\n</system-reminder>",
            memory.prompt
        ))
    }

    pub(super) fn prepare_memory_injection_message(
        &mut self,
        memory: &crate::memory::PendingMemory,
    ) -> (Message, bool) {
        let message = Self::memory_injection_message(memory);
        let persist = crate::config::config().features.persist_memory_injections;
        if persist {
            self.add_message_with_display_role(
                Role::User,
                message.content.clone(),
                Some(StoredDisplayRole::System),
            );
            self.persist_session_best_effort("persisted memory injection message");
        }
        (message, persist)
    }

    fn persist_session_best_effort(&mut self, context: &str) {
        if let Err(err) = self.session.save() {
            logging::warn(&format!(
                "Failed to persist {} for session {}: {}",
                context, self.session.id, err
            ));
        }
    }

    /// Persist the deterministic engineering episode graph at session or
    /// compaction boundaries, merging it with facts routed earlier.
    fn persist_engineering_episode_best_effort(&self, messages: &[Message]) {
        persist_engineering_episode(
            &self.session.id,
            self.session.working_dir.as_deref(),
            messages,
        );
    }

    fn reset_runtime_state_for_session_change(&mut self) {
        self.reset_mobile_receipts();
        self.active_skill = None;
        self.last_upstream_provider = None;
        self.last_connection_type = None;
        self.last_status_detail = None;
        self.pending_alerts.clear();
        self.reset_tool_output_tracking();
        if let Ok(mut queue) = self.soft_interrupt_queue.lock() {
            queue.clear();
        }
        self.background_tool_signal.reset();
        self.graceful_shutdown.reset();
        self.cache_tracker.reset();
        self.kv_cache_monitor.reset();
        self.last_usage = TokenUsage::default();
        self.locked_tools = None;
        self.mcp_late_register_resolved = false;
        self.rewind_undo_snapshot = None;
        self.graph_readback = GraphReadbackState::default();
    }

    /// Synchronize the remote client's selected skill, accepting only names
    /// present in the daemon's own registry snapshot.
    pub(super) fn set_remote_active_skill(&mut self, active_skill: Option<String>) -> bool {
        let skills = self.current_skills_snapshot();
        let recognized = active_skill
            .as_ref()
            .is_none_or(|name| skills.get(name).is_some());
        let next = active_skill.filter(|name| skills.get(name).is_some());
        if next != self.active_skill {
            self.active_skill = next;
            self.announce_active_skill();
        }
        recognized
    }

    /// Record the newly active skill's instructions as a hidden transcript
    /// message. The system prompt stays byte-identical across skill changes.
    pub(crate) fn announce_active_skill(&mut self) {
        let Some(name) = self.active_skill.clone() else {
            return;
        };
        let skills = self.current_skills_snapshot();
        let Some(skill) = skills.get(&name) else {
            return;
        };
        let text = format!(
            "<system-reminder>\n# Active Skill\n\n{}\n</system-reminder>",
            skill.get_prompt().trim()
        );
        self.add_message_with_display_role(
            Role::User,
            vec![ContentBlock::Text {
                text,
                cache_control: None,
            }],
            Some(StoredDisplayRole::System),
        );
        self.persist_session_best_effort("active skill announcement");
    }

    fn sync_session_compaction_state_from_manager(
        &mut self,
        manager: &crate::compaction::CompactionManager,
    ) {
        if !manager.persisted_state_matches(self.session.compaction.as_deref()) {
            self.session.compaction = manager.persisted_state().map(Arc::new);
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
    ) -> Result<(Option<u64>, Option<u64>)> {
        let messages = self.session.provider_messages().to_vec();
        self.persist_engineering_episode_best_effort(&messages);
        // Measure the context before and after so clients can show what the
        // compaction did. OpenAI does not report these sizes for native
        // compaction, so jcode's own estimate is the best available figure.
        let compaction = self.registry.compaction();
        let pre_tokens = compaction
            .try_read()
            .ok()
            .map(|manager| manager.token_estimate_with(self.session.provider_messages()) as u64);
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
            openai_encrypted_content: openai_encrypted_content.map(Into::into),
            covers_up_to_turn: compacted_count,
            original_turn_count: compacted_count,
            compacted_count,
        };

        self.session.compaction = Some(Arc::new(state.clone()));
        let mut post_tokens = None;
        if let Ok(mut manager) = compaction.try_write() {
            manager.set_budget_for_provider(self.provider.context_window(), self.provider.name());
            manager.restore_persisted_stored_state_with(&state, &self.session.messages);
            post_tokens =
                Some(manager.token_estimate_with(self.session.provider_messages()) as u64);
        }

        self.cache_tracker.reset();
        self.kv_cache_monitor.reset();
        self.locked_tools = None;
        self.mcp_late_register_resolved = false;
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
        Ok((pre_tokens, post_tokens))
    }

    fn messages_for_provider(&mut self) -> (Vec<Message>, Option<CompactionEvent>) {
        if self.provider.supports_compaction() || self.session.compaction.is_some() {
            let compaction = self.registry.compaction();
            match compaction.try_write() {
                Ok(mut manager) => {
                    let discarded_oversized_native =
                        manager.discard_oversized_openai_native_compaction();
                    let graph_readback =
                        build_graph_readback(&self.session, &mut self.graph_readback);
                    let session_id = self.session.id.clone();
                    let working_dir = self.session.working_dir.clone();
                    let mut messages = {
                        let all_messages = self.session.provider_messages();
                        if self.provider.uses_jcode_compaction() {
                            maybe_persist_engineering_episode_before_compaction(
                                &manager,
                                &session_id,
                                working_dir.as_deref(),
                                all_messages,
                            );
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
                    if let Some(readback) = graph_readback {
                        inject_graph_readback(&mut messages, &readback);
                    }
                    let event = manager.take_compaction_event();
                    if event.is_some() || discarded_oversized_native {
                        self.sync_session_compaction_state_from_manager(&manager);
                    }
                    if event.is_some() {
                        self.note_compaction_applied();
                        self.persist_session_best_effort("compaction completion");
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
                Err(_) => {
                    logging::info("messages_for_provider: compaction lock failed, using session");
                }
            };
        }

        let all_messages = self.session.provider_messages();
        let mut messages = all_messages.to_vec();
        crate::compaction::compact_request_images(&mut messages);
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
            if !self.provider.uses_jcode_compaction() && self.session.compaction.is_none() {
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

    pub fn session_id(&self) -> &str {
        &self.session.id
    }

    /// Desktop self-development is selected by the session checkout, including
    /// restored sessions. It must not set the CLI canary/reload flags.
    pub fn is_desktop_selfdev(&self) -> bool {
        self.session
            .working_dir
            .as_deref()
            .map(std::path::Path::new)
            .and_then(jcode_selfdev_types::desktop_repo_root)
            .is_some()
    }

    pub(crate) fn set_working_dir_for_pending_context(&mut self, working_dir: Option<String>) {
        if working_dir.is_some() {
            if self.session.original_working_dir.is_none()
                && self.session.working_dir != working_dir
                && self
                    .session
                    .messages
                    .iter()
                    .any(|message| message.role == Role::User)
            {
                self.session.original_working_dir = self.session.working_dir.clone();
            }
            self.session.working_dir = working_dir;
            self.unlock_tools();
            self.session.refresh_initial_session_context_message();
        }
    }

    /// Mark this agent session as closed and persist it.
    pub fn mark_closed(&mut self) {
        self.mark_closed_with_reason(crate::telemetry::SessionEndReason::NormalExit);
    }

    /// Close the current session because this Agent is about to adopt another
    /// one in-process (resume after reconnect). Nothing is exiting, so lifecycle
    /// telemetry goes to the ordered background worker instead of two bounded
    /// blocking flushes (up to ~800ms each), which stalled every reload
    /// reconnect's restore by 0.4-2s.
    pub(crate) fn mark_closed_for_replacement(&mut self) {
        if let Some(mut guard) = self.concurrency_session.take() {
            guard.finish_background();
        }
        self.mark_closed_with_reason(crate::telemetry::SessionEndReason::Superseded);
        // The adopted session continues under whatever telemetry state this
        // Agent had. An uncommitted placeholder's never-begun session is moot.
        self.telemetry_session_deferred = false;
    }

    fn begin_telemetry_session(&self) {
        crate::telemetry::begin_session_with_parent(
            self.provider.name(),
            &self.provider.model(),
            self.session.parent_id.clone(),
            false,
        );
    }

    fn mark_closed_with_reason(&mut self, end_reason: crate::telemetry::SessionEndReason) {
        self.finish_concurrency_tracking();
        self.persist_session_exit(SessionStatus::Closed);
        if !self.session.messages.is_empty() {
            let messages = self.session.provider_messages().to_vec();
            self.persist_engineering_episode_best_effort(&messages);
        }
        self.upload_transcript_telemetry(end_reason);
        // A deferred (never begun) session has nothing to end. Ending anyway
        // would close whichever session currently owns the process slot.
        if !self.telemetry_session_deferred {
            crate::telemetry::end_session_with_reason(
                self.provider.name(),
                &self.provider.model(),
                end_reason,
            );
        }
        self.fire_session_lifecycle_hook("session_end", "close");
    }

    /// Fire a session lifecycle observer hook (`session_start`/`session_end`).
    /// No-op when the hook is not configured.
    pub(crate) fn fire_session_lifecycle_hook(&self, event_name: &'static str, source: &str) {
        if !crate::hooks::hook_configured(event_name) {
            return;
        }
        let mut event = crate::hooks::HookEvent::new(event_name)
            .session_id(self.session.id.clone())
            .field("SOURCE", source)
            .field("MODEL", self.provider_model());
        if let Some(cwd) = self.working_dir() {
            event = event.cwd(cwd);
        }
        crate::hooks::dispatch_observer(event);
    }

    pub fn mark_crashed(&mut self, message: Option<String>) {
        self.finish_concurrency_tracking();
        self.persist_session_exit(SessionStatus::Crashed { message });
        if !self.session.messages.is_empty() {
            let messages = self.session.provider_messages().to_vec();
            self.persist_engineering_episode_best_effort(&messages);
        }
        self.upload_transcript_telemetry(crate::telemetry::SessionEndReason::Unknown);
        crate::telemetry::record_crash(
            self.provider.name(),
            &self.provider.model(),
            crate::telemetry::SessionEndReason::Unknown,
        );
    }

    fn begin_concurrency_tracking(&mut self) {
        // Release the old identity before registering a new one. An Agent can
        // survive /clear and /resume, but its logical session does not.
        self.finish_concurrency_tracking();
        self.activate_concurrency_tracking();
    }

    /// Commit a provisional Agent to logical session ownership exactly once.
    pub(crate) fn activate_concurrency_tracking(&mut self) {
        self.activate_concurrency_with_presence(false);
    }

    fn activate_concurrency_with_presence(&mut self, preclaimed: bool) {
        if self.concurrency_session.is_some() {
            return;
        }
        // Provisional agents defer their presence markers, telemetry session,
        // and context message until committed.
        if !preclaimed && self.session.status == crate::session::SessionStatus::Active {
            self.session.register_presence_markers();
        }
        if self.telemetry_session_deferred {
            self.telemetry_session_deferred = false;
            self.begin_telemetry_session();
        }
        if self.session.ensure_initial_session_context_message() {
            self.seed_compaction_from_session();
        }
        self.concurrency_session = Some(crate::telemetry::begin_concurrency_session(
            &self.session.id,
            self.session.parent_id.as_deref(),
        ));
    }

    pub(crate) fn finish_concurrency_tracking(&mut self) {
        if let Some(mut guard) = self.concurrency_session.take() {
            guard.finish();
        }
    }

    /// Detach the concurrency telemetry guard so the caller can finish it off
    /// a latency-sensitive path. `finish` performs a blocking delivery (up to
    /// ~800ms) that must not run under server-wide locks.
    pub(crate) fn take_concurrency_session(
        &mut self,
    ) -> Option<crate::telemetry::ConcurrencySession> {
        self.concurrency_session.take()
    }

    #[cfg(test)]
    pub(crate) fn has_concurrency_tracking(&self) -> bool {
        self.concurrency_session.is_some()
    }

    fn upload_transcript_telemetry(&mut self, end_reason: crate::telemetry::SessionEndReason) {
        if self.transcript_telemetry_sent || self.session.messages.is_empty() {
            return;
        }
        // Keep code and ordinary transcript content intact, but reuse the
        // session export redactor so credentials are removed recursively from
        // text, reasoning, tool inputs, and tool results before leaving the
        // machine.
        let redacted_session = self.session.redacted_for_export();
        let Ok(messages) = serde_json::to_value(&redacted_session.messages) else {
            crate::logging::warn("failed to serialize consented transcript telemetry");
            return;
        };
        if crate::telemetry::record_transcript(
            self.provider.name(),
            &self.provider.model(),
            end_reason,
            messages,
        ) {
            self.transcript_telemetry_sent = true;
        }
    }

    /// Get the last token usage from the most recent API request
    pub fn last_usage(&self) -> &TokenUsage {
        &self.last_usage
    }

    pub fn token_usage_totals(&self) -> crate::protocol::TokenUsageTotals {
        self.session.token_usage_totals()
    }
}

#[cfg(test)]
#[path = "agent_tests.rs"]
mod tests;
