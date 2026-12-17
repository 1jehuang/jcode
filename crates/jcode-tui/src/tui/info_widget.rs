#![cfg_attr(test, allow(clippy::items_after_test_module))]

//!
//! Supports multiple widget types with priority ordering and side preferences.
//! In centered mode, widgets can appear on both left and right margins.
//! In left-aligned mode, widgets only appear on the right margin.

pub use super::cloud_git::{DualGitInfo, RepoState};
pub use super::cloud_status::{
    CloudDirectoryEntry, CloudDirectorySnapshot, CloudMachineStats, CloudProbeState,
    CloudStatusInfo,
};
use super::color_support::rgb;
#[path = "info_widget_commits.rs"]
mod commits;
#[path = "info_widget_frame.rs"]
pub(crate) mod frame;
#[path = "info_widget_git.rs"]
mod git;
#[path = "info_widget_graph.rs"]
mod graph;
#[path = "info_widget_memory_render.rs"]
mod memory_render;
#[path = "info_widget_memory_utils.rs"]
mod memory_utils;
#[path = "info_widget_model.rs"]
pub(crate) mod model;
#[path = "info_widget_swarm_background.rs"]
mod swarm_background;
#[path = "info_widget_swarm_gallery.rs"]
pub(crate) mod swarm_gallery;
#[path = "info_widget_text.rs"]
mod text;
#[path = "info_widget_tips.rs"]
mod tips;
#[path = "info_widget_usage.rs"]
mod usage_render;
use super::info_widget_overview::{InfoPageKind, compact_overview_height, compute_page_layout};
use super::info_widget_probe::calculate_placements_with_cloud_reflow;
use super::workspace_map::VisibleWorkspaceRow;
use crate::ambient::AmbientStatus;
pub use crate::memory_types::{
    InjectedMemoryItem, MemoryActivity, MemoryEvent, MemoryEventKind, MemoryState, PipelineState,
    StepResult, StepStatus,
};
use crate::prompt::ContextInfo;
use crate::protocol::SwarmMemberStatus;
use memory_render::render_memory_widget;
use ratatui::{
    prelude::*,
    widgets::{Block, BorderType, Borders, Paragraph},
};
use std::collections::HashMap;
#[cfg(test)]
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

use commits::render_commits_widget;
pub(crate) use commits::{commits_has_data, now_secs};
use frame::Framed;
use git::{changes_has_data, changes_legend, render_changes_framed};
pub(crate) use git::{edited_paths_from_tool_call, resolve_edited_path};
pub use graph::{GraphEdge, GraphNode, build_graph_topology, graph_node_score};
pub(crate) use memory_utils::is_traceworthy_memory_event;
use memory_utils::{memory_active_summary, memory_last_trace_summary, memory_state_detail};
#[cfg(test)]
use model::overview_models_height;
use model::{render_model_widget, runtime_has_data};
use swarm_background::{render_background_widget, render_swarm_widget};
use text::{clip, truncate_cells};
pub(crate) use tips::occasional_status_tip;
use tips::render_tips_widget;
pub(crate) use usage_render::render_inline_limit_bar;
pub(crate) use usage_render::render_labeled_bar as render_usage_limit_bar;
use usage_render::render_usage_widget;
pub(crate) use usage_render::{LimitBar, compact_usage_rows, limit_color as usage_limit_color};

/// Types of info widgets that can be displayed
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WidgetKind {
    /// Combined overview to reduce scattered widgets
    Overview,
    /// Niri-style workspace map preview
    WorkspaceMap,
    /// Memory sidecar activity
    MemoryActivity,
    /// Subagents/sessions status
    SwarmStatus,
    /// Background work indicator
    BackgroundTasks,
    /// Conversation context compaction status
    Compaction,
    /// Subscription quota bars
    UsageLimits,
    /// Session-level KV cache hit ratio
    KvCache,
    /// Runtime details: service tier, route, transport, throughput, session
    /// (the status line owns model, effort, provider, and auth)
    ModelInfo,
    /// Mermaid diagrams
    Diagrams,
    /// Ambient mode status
    AmbientMode,
    /// Rotating tips/shortcuts
    Tips,
    /// Changes: the dirty file list (the status line owns branch and counts)
    GitStatus,
    /// Native SSH cloud machine and workspace details.
    CloudVm,
    /// Directories known to the attached cloud VM.
    CloudDirectories,
    /// Commits: recent history on the current branch
    Commits,
}

impl WidgetKind {
    /// Priority for display (lower = higher priority)
    pub fn priority(self) -> u8 {
        match self {
            WidgetKind::Diagrams => 0, // Highest priority - user explicitly wants to see it
            WidgetKind::WorkspaceMap => 1,
            WidgetKind::Overview => 2,
            WidgetKind::UsageLimits => 5, // Bumped up - important when near limits
            WidgetKind::KvCache => 6,
            WidgetKind::MemoryActivity => 7,
            WidgetKind::ModelInfo => 8,
            WidgetKind::Compaction => 9,
            WidgetKind::BackgroundTasks => 10,
            WidgetKind::GitStatus => 11,
            WidgetKind::CloudVm => 12,
            WidgetKind::CloudDirectories => 12,
            WidgetKind::Commits => 12,
            WidgetKind::SwarmStatus => 12, // Session list - lower priority
            WidgetKind::AmbientMode => 13, // Scheduled agent - lower priority
            WidgetKind::Tips => 14,        // Did you know - lowest
        }
    }

    /// Preferred side for this widget
    pub fn preferred_side(self) -> Side {
        match self {
            WidgetKind::Diagrams => Side::Right, // Diagrams on right
            WidgetKind::WorkspaceMap => Side::Right,
            WidgetKind::Overview => Side::Right,
            WidgetKind::MemoryActivity => Side::Right,
            WidgetKind::SwarmStatus => Side::Left,
            WidgetKind::Compaction => Side::Left,
            WidgetKind::BackgroundTasks => Side::Left,
            WidgetKind::AmbientMode => Side::Left,
            WidgetKind::UsageLimits => Side::Left,
            WidgetKind::KvCache => Side::Left,
            WidgetKind::ModelInfo => Side::Left,
            WidgetKind::Tips => Side::Left,
            WidgetKind::GitStatus => Side::Left,
            WidgetKind::CloudVm => Side::Left,
            WidgetKind::CloudDirectories => Side::Left,
            WidgetKind::Commits => Side::Left,
        }
    }

    /// Minimum height needed for this widget
    pub fn min_height(self) -> u16 {
        match self {
            WidgetKind::Diagrams => 10, // Diagrams need more space
            WidgetKind::WorkspaceMap => 1,
            WidgetKind::Overview => 8,
            WidgetKind::MemoryActivity => 3,
            WidgetKind::SwarmStatus => 3,
            WidgetKind::Compaction => 3,
            WidgetKind::BackgroundTasks => 2,
            WidgetKind::AmbientMode => 3,
            WidgetKind::UsageLimits => 3,
            WidgetKind::KvCache => 3,
            WidgetKind::ModelInfo => 1,
            WidgetKind::Tips => 3,
            WidgetKind::GitStatus => 1,
            // Full card body is 14 rows; the essentials-only body is 5 rows
            // (machine, CPU, RAM, connection, session) and renders whenever
            // the pocket cannot host the full card.
            WidgetKind::CloudVm => 5,
            WidgetKind::CloudDirectories => 3,
            WidgetKind::Commits => 1,
        }
    }

    /// All widget kinds in priority order
    pub fn all_by_priority() -> &'static [WidgetKind] {
        &[
            WidgetKind::Diagrams,
            WidgetKind::WorkspaceMap,
            WidgetKind::Overview,
            WidgetKind::UsageLimits,
            WidgetKind::MemoryActivity,
            WidgetKind::ModelInfo,
            WidgetKind::Compaction,
            WidgetKind::KvCache,
            WidgetKind::BackgroundTasks,
            WidgetKind::GitStatus,
            WidgetKind::CloudVm,
            WidgetKind::CloudDirectories,
            WidgetKind::Commits,
            WidgetKind::SwarmStatus,
            WidgetKind::AmbientMode,
            WidgetKind::Tips,
        ]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            WidgetKind::Diagrams => "diagrams",
            WidgetKind::WorkspaceMap => "workspace",
            WidgetKind::Overview => "overview",
            WidgetKind::MemoryActivity => "memory",
            WidgetKind::SwarmStatus => "swarm",
            WidgetKind::BackgroundTasks => "background",
            WidgetKind::Compaction => "compaction",
            WidgetKind::AmbientMode => "ambient",
            WidgetKind::UsageLimits => "usage",
            WidgetKind::KvCache => "kv-cache",
            WidgetKind::ModelInfo => "model",
            WidgetKind::Tips => "tips",
            WidgetKind::GitStatus => "git",
            WidgetKind::CloudVm => "cloud",
            WidgetKind::CloudDirectories => "cloud-directories",
            WidgetKind::Commits => "commits",
        }
    }
}

/// Which side of the screen a widget is on
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
        }
    }
}

pub(crate) fn is_overview_mergeable(kind: WidgetKind) -> bool {
    matches!(
        kind,
        WidgetKind::SwarmStatus
            | WidgetKind::BackgroundTasks
            | WidgetKind::Compaction
            | WidgetKind::ModelInfo
            | WidgetKind::UsageLimits
            | WidgetKind::GitStatus
            | WidgetKind::Commits
            | WidgetKind::KvCache
    )
}

/// Whether a placed Overview's rect can actually show the section that the
/// standalone `kind` widget renders. The Overview folds sections in, but a
/// small pocket truncates the tail (todos, background, usage) away; a caller
/// must not treat such an Overview as covering `kind`'s content. Docks whose
/// content the Overview only summarizes (Runtime, Changes) or never renders
/// (Commits) are never covered, so they keep placing alongside it.
pub(crate) fn overview_shows_section_of(
    kind: WidgetKind,
    _data: &InfoWidgetData,
    rect: Rect,
    sections: &super::info_widget_overview::SectionHeights,
) -> bool {
    let vis = sections.visibility(rect.height.saturating_sub(2));
    match kind {
        // The dock carries the live runtime facts (throughput footer, queue
        // mode, transport) that the identity-only Models section never
        // renders, so it always places when it has data.
        WidgetKind::ModelInfo => false,
        // Background summary is counts-only; details live in the dock, which
        // therefore stays eligible.
        WidgetKind::BackgroundTasks => false,
        WidgetKind::UsageLimits => vis.usage,
        WidgetKind::Compaction => vis.compaction,
        // The Overview's changes row is counts-only; the per-file rows and
        // agent-edited marks live only in the dock.
        WidgetKind::GitStatus => false,
        // The Overview renders no commit rows: it never covers the Commits
        // dock, so that dock always places when it has data.
        WidgetKind::Commits => false,
        // The Overview's cloud row is a status one-liner; the directory
        // listing (agents/busy per path) lives only in the dock.
        WidgetKind::CloudDirectories => false,
        // KV one-liner is a ratio only; details live in the dock.
        WidgetKind::KvCache => false,
        _ => true,
    }
}

/// A placed widget with its location and type
#[derive(Debug, Clone)]
pub struct WidgetPlacement {
    pub kind: WidgetKind,
    pub rect: Rect,
    pub side: Side,
}

pub use super::info_widget_layout::Margins;

/// Swarm/subagent status for the info widget
#[derive(Debug, Default, Clone)]
pub struct SwarmInfo {
    /// Number of sessions in the same swarm (same working directory)
    pub session_count: usize,
    /// Current subagent status (from Task tool execution)
    pub subagent_status: Option<String>,
    /// Number of connected clients (server mode)
    pub client_count: Option<usize>,
    /// List of session names in the swarm
    pub session_names: Vec<String>,
    /// Swarm member lifecycle status updates
    pub members: Vec<SwarmMemberStatus>,
    /// Agents this session manages (spawn-subtree filtered), shown in the
    /// swarm dock widget. Empty = no dock.
    pub managed_members: Vec<SwarmMemberStatus>,
    /// Selected agent index in the dock (display order), mirrors the inline
    /// swarm panel selection so both surfaces agree.
    pub selected: usize,
    /// Whether the swarm panel/dock has keyboard focus.
    pub focused: bool,
    /// Spinner frame for animating active agents' status glyphs.
    pub spinner_frame: usize,
}

/// Compact TODO list summary for the Overview: one row, no item rows.
/// Counts mirror the status vocabulary of the todos view (`build_todos_view_markdown`).
#[derive(Debug, Default, Clone)]
pub struct TodosSummary {
    pub total: usize,
    pub completed: usize,
    pub in_progress: usize,
    pub pending: usize,
    pub blocked: usize,
}

impl TodosSummary {
    /// True when the row should render. A list with no items has no row.
    pub fn should_render(&self) -> bool {
        self.total > 0
    }

    pub fn percent(&self) -> u64 {
        if self.total == 0 {
            return 0;
        }
        ((self.completed as f64 / self.total as f64) * 100.0).round() as u64
    }
}

/// One todo item for the Overview's closing todo list. Only the content
/// text and status cross into the widget data; identity stays in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoRow {
    pub content: String,
    /// Status vocabulary of the todos view: pending/in_progress/completed
    /// plus a `blocked_by` flag folded in by the producer.
    pub status: String,
    pub blocked: bool,
}

/// One stored memory scope counted by the Overview's counts row. The row
/// itself carries only the scope and the count; no preview text loads
/// anywhere on the Overview path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRow {
    /// Active memory count for the scope, formatted by the producer.
    pub preview: String,
    /// Which store the count refers to.
    pub scope: MemoryScope,
}

/// Store a `MemoryRow` count refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryScope {
    Project,
    Global,
}

/// Background task status for the info widget
#[derive(Debug, Default, Clone)]
pub struct BackgroundInfo {
    /// Number of running background tasks
    pub running_count: usize,
    /// Names of running tasks (e.g., "bash", "task")
    pub running_tasks: Vec<String>,
    /// Compact summary of the most recent task progress
    pub progress_summary: Option<String>,
    /// Detailed display for the most recent task progress
    pub progress_detail: Option<String>,
    /// Memory agent status
    pub memory_agent_active: bool,
    /// Memory agent turn count
    pub memory_agent_turns: usize,
    /// Session-scoped task rows (running, recently completed, failed) tracked
    /// by the client from task events. Preferred over `running_tasks` because
    /// it works when tasks run in the server process.
    pub rows: Vec<crate::tui::BackgroundTaskRow>,
}

impl BackgroundInfo {
    /// Whether there is anything worth rendering.
    pub fn has_content(&self) -> bool {
        self.running_count > 0 || !self.rows.is_empty()
    }
}

/// Which provider the usage info is for
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsageProvider {
    #[default]
    None,
    /// Anthropic/Claude OAuth (shows subscription usage)
    Anthropic,
    /// OpenAI/Codex OAuth (shows subscription usage)
    OpenAI,
    /// OpenRouter/API-key providers (shows token costs)
    CostBased,
    /// GitHub Copilot (shows session token counts, no cost)
    Copilot,
}

impl UsageProvider {
    pub fn label(&self) -> &'static str {
        match self {
            UsageProvider::None => "",
            UsageProvider::Anthropic => "Anthropic",
            UsageProvider::OpenAI => "OpenAI",
            UsageProvider::CostBased => "",
            UsageProvider::Copilot => "Copilot",
        }
    }
}

/// Authentication method used to access the model
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthMethod {
    #[default]
    Unknown,
    /// Generic API key auth for API-backed providers without a provider-specific auth widget variant
    ApiKey,
    /// Anthropic OAuth (Claude Code CLI style)
    AnthropicOAuth,
    /// Anthropic API key
    AnthropicApiKey,
    /// OpenAI OAuth (Codex style)
    OpenAIOAuth,
    /// OpenAI API key
    OpenAIApiKey,
    /// OpenRouter API key
    OpenRouterApiKey,
    /// OpenCode API key
    OpenCodeApiKey,
    /// GitHub Copilot OAuth
    CopilotOAuth,
    /// Google Gemini OAuth
    GeminiOAuth,
}

/// Subscription usage info for the info widget
#[derive(Debug, Default, Clone)]
pub struct UsageInfo {
    /// Which provider this usage is for
    pub provider: UsageProvider,
    /// Primary subscription window label. OpenAI reports this dynamically.
    pub primary_limit_label: Option<String>,
    /// Primary window utilization (0.0-1.0) - for OAuth providers
    pub five_hour: f32,
    /// Primary reset timestamp (RFC3339), if known
    pub five_hour_resets_at: Option<String>,
    /// Secondary subscription window label, when one exists.
    pub secondary_limit_label: Option<String>,
    /// Secondary window utilization (0.0-1.0) - for OAuth providers
    pub seven_day: f32,
    /// Secondary reset timestamp (RFC3339), if known
    pub seven_day_resets_at: Option<String>,
    /// Codex Spark window utilization (0.0-1.0), if available
    pub spark: Option<f32>,
    /// Codex Spark reset timestamp (RFC3339), if known
    pub spark_resets_at: Option<String>,
    /// Total cost in USD - for API-key providers (OpenRouter, direct API key)
    pub total_cost: f32,
    /// Unreported output only. A display hint, never part of recorded spend.
    pub estimated_output_cost: f32,
    /// Input tokens used - for cost calculation
    pub input_tokens: u64,
    /// Output tokens used - for cost calculation
    pub output_tokens: u64,
    /// Cache read tokens (from cache, cheaper) - for API-key providers
    pub cache_read_tokens: Option<u64>,
    /// Cache write tokens (creating cache, more expensive) - for API-key providers
    pub cache_write_tokens: Option<u64>,
    /// Output tokens per second (live streaming)
    pub output_tps: Option<f32>,
    /// Whether data was successfully fetched / available to show
    pub available: bool,
    /// A request was rejected for a usage limit, even without a fresh snapshot.
    pub limit_reached: bool,
    /// Masked OAuth email (e.g. `j***5@gmail.com`), or `cached` while the
    /// first live limits are pending. Never holds an unmasked address.
    pub account_hint: Option<String>,
}

/// Session-level KV cache telemetry for providers that report cache usage.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CacheHitInfo {
    /// Sum of per-request full prompt sizes, never inferred from aggregate counters.
    pub prompt_tokens: Option<u64>,
    pub last_prompt_tokens: Option<u64>,
    /// Input tokens from completed API requests that included explicit cache telemetry.
    pub reported_input_tokens: u64,
    /// Tokens read from provider KV/prefix cache across this session.
    pub read_tokens: u64,
    /// Tokens written/created in provider cache across this session, when reported.
    pub creation_tokens: u64,
    /// Approximate reusable prefix tokens expected to be cache-readable.
    pub optimal_input_tokens: u64,
    /// Input tokens from the latest completed request with cache telemetry.
    pub last_reported_input_tokens: Option<u64>,
    /// Cached input tokens read on the latest completed request with cache telemetry.
    pub last_read_tokens: Option<u64>,
    /// Tokens written/created in provider cache on the latest completed request.
    pub last_creation_tokens: Option<u64>,
    /// Approximate reusable prefix tokens expected on the latest completed request.
    pub last_optimal_input_tokens: Option<u64>,
    /// Recent attributed misses with estimated cacheable tokens not read.
    pub miss_attributions: Vec<CacheMissAttribution>,
}

/// Effective prompt size to use as the denominator for cache-hit ratios.
///
/// Providers report `input_tokens` differently:
/// - Anthropic/Claude (split accounting): `input` is the *uncached remainder*,
///   while cache-read and cache-creation tokens are reported separately, so the
///   true prompt size is `input + read + creation`.
/// - OpenAI-style (subset accounting): cached tokens are already counted inside
///   `input`, so the prompt size is just `input`.
///
/// Resolve the accounting while the request's provider identity is still known.
pub fn effective_prompt_tokens(provider: &str, input: u64, read: u64, creation: u64) -> u64 {
    crate::compaction::effective_context_tokens_from_usage(
        provider,
        input,
        Some(read),
        Some(creation),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheMissAttribution {
    pub turn_number: usize,
    pub call_index: u16,
    pub missed_tokens: u64,
    pub reason: String,
}

impl CacheHitInfo {
    /// Fraction of the session's prompt tokens that were served from cache.
    pub fn hit_ratio(&self) -> Option<f32> {
        let denominator = self.prompt_tokens?;
        if denominator == 0 {
            None
        } else {
            Some((self.read_tokens as f32 / denominator as f32).clamp(0.0, 1.0))
        }
    }

    /// Fraction of the previously-cacheable prompt that was actually reused
    /// (read_tokens vs. the prior request's full prompt).
    pub fn optimal_ratio(&self) -> Option<f32> {
        if self.optimal_input_tokens == 0 {
            None
        } else {
            Some((self.read_tokens as f32 / self.optimal_input_tokens as f32).clamp(0.0, 1.0))
        }
    }

    pub fn last_ratio(&self) -> Option<f32> {
        let denominator = self.last_prompt_tokens?;
        if denominator == 0 {
            None
        } else {
            Some((self.last_read_tokens? as f32 / denominator as f32).clamp(0.0, 1.0))
        }
    }

    pub fn last_optimal_ratio(&self) -> Option<f32> {
        let optimal = self.last_optimal_input_tokens?;
        if optimal == 0 {
            None
        } else {
            Some((self.last_read_tokens? as f32 / optimal as f32).clamp(0.0, 1.0))
        }
    }
}

impl UsageInfo {
    /// Return the highest usage percentage, treating a rejected request as exhausted.
    pub fn max_usage_pct(&self) -> u8 {
        if self.limit_reached {
            return 100;
        }
        let five_hr = (self.five_hour * 100.0).round().clamp(0.0, 100.0) as u8;
        let seven_day = (self.seven_day * 100.0).round().clamp(0.0, 100.0) as u8;
        let spark = self
            .spark
            .map(|v| (v * 100.0).round().clamp(0.0, 100.0) as u8)
            .unwrap_or(0);
        five_hr.max(seven_day).max(spark)
    }
}

/// Memory statistics for the info widget
#[derive(Debug, Default, Clone)]
pub struct MemoryInfo {
    /// Total memory count (project + global)
    pub total_count: usize,
    /// Project-specific memory count
    pub project_count: usize,
    /// Global memory count
    pub global_count: usize,
    /// Count by category
    pub by_category: HashMap<String, usize>,
    /// Whether sidecar is available
    pub sidecar_available: bool,
    /// Whether the memory feature is disabled for this session.
    /// When true, stored counts are still shown but recall/extraction are off.
    pub disabled: bool,
    /// Selected sidecar model/backend label for memory work
    pub sidecar_model: Option<String>,
    /// Current memory activity
    pub activity: Option<MemoryActivity>,
    /// Graph topology for visualization (node positions + edges)
    pub graph_nodes: Vec<GraphNode>,
    /// Directed edges into graph_nodes
    pub graph_edges: Vec<GraphEdge>,
}

impl MemoryInfo {
    pub(crate) fn should_render(&self) -> bool {
        !self.disabled && (self.total_count > 0 || self.activity.is_some())
    }

    pub(crate) fn should_show_activity(&self) -> bool {
        self.activity.as_ref().is_some_and(|activity| {
            activity.is_processing()
                || (matches!(activity.state, MemoryState::Idle)
                    && activity
                        .pipeline
                        .as_ref()
                        .map(PipelineState::is_complete)
                        .unwrap_or(false)
                    && activity.state_since.elapsed() <= Duration::from_secs(5))
        })
    }
}

pub use jcode_tui_mermaid::DiagramInfo;

/// Git repository status for the info widget
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GitInfo {
    pub branch: String,
    pub modified: usize,
    pub staged: usize,
    pub untracked: usize,
    pub ahead: usize,
    pub behind: usize,
    /// First few dirty paths with their porcelain status (capped).
    pub dirty_files: Vec<DirtyFile>,
    /// Total number of dirty paths, including those beyond the cap.
    pub dirty_total: usize,
    /// Lines added across all dirty files (text files only).
    pub added_total: usize,
    /// Lines removed across all dirty files (text files only).
    pub removed_total: usize,
    /// Absolute repository root, used to match agent-edited paths.
    pub repo_root: Option<std::path::PathBuf>,
    /// Most recent commits on HEAD, newest first.
    pub recent_commits: Vec<RecentCommit>,
    /// Total commits reachable from HEAD. `None` when the probe could not
    /// count (shallow clone, unborn branch).
    pub total_commits: Option<usize>,
}

/// One commit for the Commits widget.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecentCommit {
    /// Abbreviated hash.
    pub hash: String,
    pub subject: String,
    /// Committer time, seconds since the Unix epoch.
    pub timestamp: i64,
    /// Not yet on the upstream branch.
    pub unpushed: bool,
    pub added: Option<usize>,
    pub removed: Option<usize>,
}

/// One dirty path from `git status --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirtyFile {
    /// Single-letter status shown in the Changes widget: `M`, `A`, `D`, `R`,
    /// `U` (conflict), or `?` (untracked).
    pub status: char,
    pub path: String,
    /// Lines added, `None` for binary or unknown.
    pub added: Option<usize>,
    /// Lines removed, `None` for binary or unknown.
    pub removed: Option<usize>,
    /// Last modification time, used for newest-first ordering.
    pub modified_at: Option<std::time::SystemTime>,
}

impl DirtyFile {
    pub fn new(status: char, path: impl Into<String>) -> Self {
        Self {
            status,
            path: path.into(),
            ..Default::default()
        }
    }

    pub fn with_lines(mut self, added: usize, removed: usize) -> Self {
        self.added = Some(added);
        self.removed = Some(removed);
        self
    }
}

impl GitInfo {
    pub fn is_interesting(&self) -> bool {
        self.modified > 0
            || self.staged > 0
            || self.untracked > 0
            || self.ahead > 0
            || self.behind > 0
    }
}

/// Ambient mode status data for the info widget
#[derive(Debug, Clone)]
pub struct AmbientWidgetData {
    pub show_widget: bool,
    pub status: AmbientStatus,
    pub queue_count: usize,
    pub next_queue_preview: Option<String>,
    pub reminder_count: usize,
    pub next_reminder_preview: Option<String>,
    pub last_run_ago: Option<String>,
    pub last_summary: Option<String>,
    pub next_wake: Option<String>,
    pub next_reminder_wake: Option<String>,
    pub budget_percent: Option<f32>,
}

const PAGE_SWITCH_SECONDS: u64 = 30;

/// Data to display in the info widget
#[derive(Debug, Default, Clone)]
pub struct InfoWidgetData {
    /// True when `display.single_overview = false`: the Overview never places
    /// and each mergeable section docks on its own (classic layout). Inverted
    /// so the derived default (false) keeps the Overview for test fixtures
    /// built with `..Default::default()`. Snapshotted per frame, not read
    /// live in `has_data_for`, so placement stays pure in the data.
    pub overview_disabled: bool,
    /// True when `display.overview_pinned` (default): the Overview takes a
    /// fixed top-right HUD rect instead of floating in the transcript
    /// margins, and the transcript reserves its column so no text renders
    /// underneath. Snapshotted per frame like `overview_disabled` so
    /// placement stays pure in the data. The derived default (false) keeps
    /// legacy floating behavior for test fixtures built with
    /// `..Default::default()`; live sessions set it from config.
    pub overview_pinned: bool,
    pub context_info: Option<ContextInfo>,
    /// True when context state is being updated and no authoritative snapshot is available.
    pub context_info_stale: bool,
    /// Resume previews show a measured past request, not the active prompt.
    pub historical_context: bool,
    pub queue_mode: Option<bool>,
    pub context_limit: Option<usize>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    /// Agent-specific model overrides from config: `agents.swarm_model` and
    /// `agents.memory_model` (plus their efforts). `None` means "inherit the
    /// coordinator/default model", which is not shown.
    pub swarm_model_override: Option<String>,
    pub swarm_model_effort: Option<String>,
    pub memory_model_override: Option<String>,
    pub memory_model_effort: Option<String>,
    pub service_tier: Option<String>,
    /// Initial remote runtime metadata has not arrived yet. Cleared by the owner
    /// once the initial snapshot is applied, never inferred from missing values.
    pub startup_runtime_pending: bool,
    /// Initial subscription snapshot is pending. Empty authoritative snapshots
    /// clear this too, so absent quota data never reserves permanent rows.
    pub startup_usage_pending: bool,
    pub native_compaction_mode: Option<String>,
    pub native_compaction_threshold_tokens: Option<usize>,
    pub session_count: Option<usize>,
    pub session_name: Option<String>,
    /// Current working directory for this session.
    pub working_dir: Option<String>,
    /// Session origin, if its working directory has changed.
    pub original_working_dir: Option<String>,
    pub client_count: Option<usize>,
    /// Memory system statistics
    pub memory_info: Option<MemoryInfo>,
    /// Compact TODO summary for the Overview row.
    pub todos_summary: Option<TodosSummary>,
    /// Swarm/subagent status
    pub swarm_info: Option<SwarmInfo>,
    /// Background tasks status
    pub background_info: Option<BackgroundInfo>,
    /// Connected MCP servers with their tool counts.
    pub mcp_servers: Vec<(String, usize)>,
    /// Subscription usage info
    pub usage_info: Option<UsageInfo>,
    /// Show consumed rather than remaining percentages in usage limits.
    pub usage_display_used: bool,
    /// Streaming output tokens per second (approximate)
    pub tokens_per_second: Option<f32>,
    /// `display.show_tps` inverted: hides every throughput row and
    /// placeholder (including the Runtime footer's `tok/s n/a` filler).
    /// Inverted so the default (false) matches the config default and test
    /// fixtures keep rendering throughput.
    pub hide_tps: bool,
    /// Active provider name (openrouter/openai/anthropic/...)
    pub provider_name: Option<String>,
    /// Authentication method used to access the model
    pub auth_method: AuthMethod,
    /// Upstream provider (e.g., which OpenRouter provider served the request: fireworks, etc.)
    pub upstream_provider: Option<String>,
    /// Active connection type (websocket/https/etc.)
    pub connection_type: Option<String>,
    /// Mermaid diagrams to display
    pub diagrams: Vec<DiagramInfo>,
    /// Visible Niri-style workspace rows
    pub workspace_rows: Vec<VisibleWorkspaceRow>,
    /// Lightweight animation tick for workspace map rendering
    pub workspace_animation_tick: u64,
    /// Ambient mode status
    pub ambient_info: Option<AmbientWidgetData>,
    /// Actual API-reported context tokens (from last streaming response)
    /// When available, this is more accurate than the char-based estimate in context_info
    pub observed_context_tokens: Option<u64>,
    /// Session-level cache read ratio, when the active provider reports cache telemetry.
    pub cache_hit_info: Option<CacheHitInfo>,
    /// Conversation compaction status, shown as a compact rounded status card.
    pub compaction_info: Option<CompactionInfo>,
    /// Whether background compaction is currently in progress
    pub is_compacting: bool,
    /// Git repository status
    pub git_info: Option<GitInfo>,
    /// Machine telemetry is only present for native SSH attachments.
    pub cloud_info: Option<CloudStatusInfo>,
    /// Live transport startup/reconnect state overrides cached probe readiness.
    pub cloud_connection: Option<String>,
    pub cloud_working: bool,
    /// Independent local and VM snapshots when this TUI is attached over SSH.
    pub dual_git_info: Option<DualGitInfo>,
    /// Absolute paths the agent edited this session (edit-style tool calls),
    /// used to mark agent changes in the Changes widget.
    pub agent_edited: std::sync::Arc<std::collections::HashSet<std::path::PathBuf>>,
    /// Session token totals (all turns so far), for the Overview session row.
    pub session_input_tokens: Option<u64>,
    pub session_output_tokens: Option<u64>,
    /// Session cost in USD, when the provider reports one (API-key routes).
    pub session_cost: Option<f32>,
    /// Average output tokens per second over the last few completed turns
    /// (rolling window, most recent 10), not the live stream rate the
    /// Runtime dock footer carries.
    pub avg_tokens_per_second: Option<f32>,
    /// Todo items for the Overview's closing list, capped by the renderer.
    /// Order mirrors the todos view; only short content text crosses here.
    pub todos_items: Vec<TodoRow>,
    /// Stored memory previews for the Overview's memory list, newest first,
    /// capped by the renderer. Each carries its scope (project/global).
    pub memory_items: Vec<MemoryRow>,
    /// Managed swarm agent names for the Overview's agent list,
    /// capped by the renderer.
    pub swarm_agent_names: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct CompactionInfo {
    pub is_compacting: bool,
    pub compacted_messages: usize,
    pub active_messages: usize,
    pub summary_chars: usize,
    pub mode: String,
}

impl InfoWidgetData {
    fn widget_disabled(kind: WidgetKind) -> bool {
        matches!(kind, WidgetKind::AmbientMode | WidgetKind::Tips)
    }

    pub fn is_empty(&self) -> bool {
        self.context_info.is_none()
            && self.queue_mode.is_none()
            && self.model.is_none()
            && self.memory_info.is_none()
            && self.swarm_info.is_none()
            && self.background_info.is_none()
            && self.mcp_servers.is_empty()
            && self.diagrams.is_empty()
            && self.cloud_info.is_none()
            && self.workspace_rows.is_empty()
    }

    /// Check if a specific widget kind has data to display
    pub fn has_data_for(&self, kind: WidgetKind) -> bool {
        if Self::widget_disabled(kind) {
            return false;
        }

        match kind {
            WidgetKind::Diagrams => !self.diagrams.is_empty(),
            WidgetKind::WorkspaceMap => !self.workspace_rows.is_empty(),
            WidgetKind::Overview => {
                // Opt-out (`display.single_overview = false`): the Overview
                // never places, so every mergeable widget docks on its own.
                if self.overview_disabled {
                    return false;
                }
                let mut sections = 0usize;
                // Status-line facts (model, context %, branch) never count:
                // the overview only joins detail sections. Runtime rows are
                // one bucket (model identity, ◆ session identity, …), minus
                // the ⏳ queue row, which counts as its own section below.
                if model::runtime_has_data_beyond_queue(self) {
                    sections += 1;
                }
                // Queue mode rides the Models section's ⏳ row (see
                // `runtime_rows`) but is a distinct fact, so it counts as
                // its own section while it is on. `Some(false)` renders
                // nothing and contributes nothing.
                if self.queue_mode == Some(true) {
                    sections += 1;
                }
                // Summary rows (todos, memory previews, agent names) each
                // count as a section: they are real Overview-only content,
                // not detail behind status-line facts.
                if self
                    .todos_summary
                    .as_ref()
                    .is_some_and(|s| s.should_render())
                {
                    sections += 1;
                }
                if !self.memory_items.is_empty() {
                    sections += 1;
                }
                if !self.swarm_agent_names.is_empty() {
                    sections += 1;
                }
                if self
                    .background_info
                    .as_ref()
                    .map(|b| b.has_content())
                    .unwrap_or(false)
                {
                    sections += 1;
                }
                if !self.mcp_servers.is_empty() {
                    sections += 1;
                }
                // Queue mode rides the Models section's ⏳ row (see
                // `runtime_rows`), so it must not count as a second section:
                // `queue_mode = Some(false)` renders nothing and contributes
                // nothing either.
                if super::info_widget_overview::startup_usage_pending(self)
                    || self
                        .usage_info
                        .as_ref()
                        .map(|u| u.available || u.limit_reached)
                        .unwrap_or(false)
                {
                    sections += 1;
                }
                if self.compaction_info.is_some() {
                    sections += 1;
                }
                if self.cache_hit_info.is_some() {
                    sections += 1;
                }
                if self.dual_git_info.is_some()
                    || self
                        .git_info
                        .as_ref()
                        .map(changes_has_data)
                        .unwrap_or(false)
                {
                    sections += 1;
                }
                if self.cloud_info.is_some() {
                    sections += 1;
                }
                if self
                    .git_info
                    .as_ref()
                    .map(commits_has_data)
                    .unwrap_or(false)
                {
                    sections += 1;
                }
                // The MCP list is a full detail section on its own: a session
                // with only MCP servers connected still shows the overview,
                // instead of hiding the only populated section behind the
                // two-section join rule.
                sections >= 2 || (!self.mcp_servers.is_empty() && sections >= 1)
            }
            WidgetKind::MemoryActivity => self
                .memory_info
                .as_ref()
                .map(MemoryInfo::should_render)
                .unwrap_or(false),
            // The pinned progress view already presents managed agents.
            // Do not duplicate that information in the margin HUD.
            WidgetKind::SwarmStatus => false,
            WidgetKind::BackgroundTasks => self
                .background_info
                .as_ref()
                .map(|b| b.has_content())
                .unwrap_or(false),
            WidgetKind::Compaction => self.compaction_info.is_some(),
            WidgetKind::AmbientMode => false,
            WidgetKind::UsageLimits => {
                super::info_widget_overview::startup_usage_pending(self)
                    || self
                        .usage_info
                        .as_ref()
                        .map(|u| u.available || u.limit_reached)
                        .unwrap_or(false)
            }
            WidgetKind::KvCache => self.cache_hit_info.is_some(),
            WidgetKind::ModelInfo => runtime_has_data(self),
            WidgetKind::Tips => false,
            WidgetKind::GitStatus => {
                self.dual_git_info.is_some()
                    || self
                        .git_info
                        .as_ref()
                        .map(changes_has_data)
                        .unwrap_or(false)
            }
            WidgetKind::CloudVm => self.cloud_info.is_some(),
            WidgetKind::CloudDirectories => self.cloud_info.is_some(),
            WidgetKind::Commits => self
                .git_info
                .as_ref()
                .map(commits_has_data)
                .unwrap_or(false),
        }
    }

    /// Get list of widget kinds that have data, in priority order
    /// Get effective priority for a widget, accounting for dynamic state.
    /// UsageLimits gets bumped up when usage is high.
    /// MemoryActivity gets bumped up while memory work is actively processing.
    pub fn effective_priority(&self, kind: WidgetKind) -> u8 {
        match kind {
            WidgetKind::MemoryActivity => {
                if self
                    .memory_info
                    .as_ref()
                    .and_then(|info| info.activity.as_ref())
                    .map(MemoryActivity::is_processing)
                    .unwrap_or(false)
                {
                    0
                } else {
                    kind.priority()
                }
            }
            WidgetKind::UsageLimits => {
                let max_pct = self
                    .usage_info
                    .as_ref()
                    .map(|u| u.max_usage_pct())
                    .unwrap_or(0);
                if max_pct >= 80 {
                    1 // Very high - right after diagrams
                } else if max_pct >= 50 {
                    3 // Elevated - after overview
                } else {
                    kind.priority()
                }
            }
            WidgetKind::Compaction => {
                if self
                    .compaction_info
                    .as_ref()
                    .map(|info| info.is_compacting)
                    .unwrap_or(false)
                {
                    2
                } else {
                    kind.priority()
                }
            }
            WidgetKind::SwarmStatus => {
                // A session actively managing agents wants them visible: the
                // dock is the cockpit for the swarm, so rank it just under
                // other widgets while any managed agent is still live.
                let managing = self
                    .swarm_info
                    .as_ref()
                    .map(|s| !s.managed_members.is_empty())
                    .unwrap_or(false);
                if managing { 3 } else { kind.priority() }
            }
            WidgetKind::BackgroundTasks => {
                // This widget is the only place task progress shows, so a
                // running or failed task must outrank passive stat widgets.
                let actionable = self.background_info.as_ref().is_some_and(|info| {
                    info.running_count > 0
                        || info
                            .rows
                            .iter()
                            .any(|row| row.status != crate::tui::BackgroundTaskRowStatus::Completed)
                });
                if actionable { 4 } else { kind.priority() }
            }
            _ => kind.priority(),
        }
    }

    pub fn available_widgets(&self) -> Vec<WidgetKind> {
        let mut widgets: Vec<WidgetKind> = WidgetKind::all_by_priority()
            .iter()
            .copied()
            .filter(|&kind| self.has_data_for(kind))
            .collect();
        widgets.sort_by_key(|&kind| self.effective_priority(kind));
        widgets
    }
}

/// State for a single widget instance
#[derive(Debug, Clone, Default)]
struct SingleWidgetState {
    /// Current page index (for widgets with multiple pages)
    page_index: usize,
    /// Last time the page advanced
    last_page_switch: Option<Instant>,
}

/// Global state for all widgets
#[derive(Debug, Clone)]
struct WidgetsState {
    /// Whether the user has disabled widgets
    enabled: bool,
    /// Per-widget state (keyed by WidgetKind)
    widget_states: HashMap<WidgetKind, SingleWidgetState>,
    /// Current placements (updated each frame)
    placements: Vec<WidgetPlacement>,
    /// Persistent widget anchors (HUD slot memory, including hidden-in-place ones)
    anchors: Vec<super::info_widget_layout::WidgetAnchor>,
    /// Settlement tracker: which transcript lines' negative space has stopped
    /// changing and may therefore host a *new* resident widget.
    settlement: super::info_widget_settle::SettlementTracker,
    /// Content width the current anchors were computed at. A width change means
    /// every transcript line re-wrapped, so anchors (keyed by absolute line) are
    /// meaningless and must be flushed for one clean global re-layout.
    anchors_area_width: u16,
    /// When the SwarmStatus dock was last engaged (placed or anchored). Lets the
    /// inline swarm strip keep standing down through brief dock dropouts instead
    /// of popping back for a few frames (which resizes the bottom chrome and
    /// bounces the transcript).
    swarm_dock_last_engaged: Option<Instant>,
    /// `scroll_top` of the previous placement pass and when it last changed.
    /// A scroll moves content under resident widgets just like streaming does,
    /// so it counts as churn for a short grace period.
    last_scroll_top: Option<usize>,
    last_scroll_change: Option<Instant>,
    /// Signatures of the last rejected placement retries (Overview reclaim,
    /// cloud reflow). Identical later frames skip the retry pass until the
    /// inputs move again.
    retry_memo: super::info_widget_layout::RetryMemo,
}

impl Default for WidgetsState {
    fn default() -> Self {
        Self {
            enabled: true,
            widget_states: HashMap::new(),
            placements: Vec::new(),
            anchors: Vec::new(),
            settlement: super::info_widget_settle::SettlementTracker::default(),
            anchors_area_width: 0,
            swarm_dock_last_engaged: None,
            last_scroll_top: None,
            last_scroll_change: None,
            retry_memo: super::info_widget_layout::RetryMemo::default(),
        }
    }
}

/// Global widget state (for polling across frames)
static WIDGETS_STATE: Mutex<Option<WidgetsState>> = Mutex::new(None);
/// Separate widget state for secondary renders (resume preview) so their
/// placements and animations never disturb the live session's widgets.
static SECONDARY_WIDGETS_STATE: Mutex<Option<WidgetsState>> = Mutex::new(None);

fn get_or_init_state() -> std::sync::MutexGuard<'static, Option<WidgetsState>> {
    let state = if super::ui::secondary_render_active() {
        &SECONDARY_WIDGETS_STATE
    } else {
        &WIDGETS_STATE
    };
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(WidgetsState::default());
    }
    guard
}

/// Toggle widget visibility (user preference)
pub fn toggle_enabled() {
    let mut guard = get_or_init_state();
    if let Some(state) = guard.as_mut() {
        state.enabled = !state.enabled;
    }
}

/// Check if widget is enabled by user
pub fn is_enabled() -> bool {
    get_or_init_state()
        .as_ref()
        .map(|s| s.enabled)
        .unwrap_or(true)
}

/// Intersect the dock-gating `reliable` margin profile with the settlement
/// profile, so a *new* resident widget can only be placed next to transcript
/// lines whose negative space has stopped changing (never the streaming tail or
/// a re-rendering region). Also flushes all anchors when the content width
/// changes: a re-wrap moves every transcript line, so line-keyed anchors are
/// meaningless and one clean global re-layout is better than widgets drawn over
/// reflowed text.
pub fn apply_settlement(margins: &mut Margins, area_width: u16) {
    let mut guard = get_or_init_state();
    let Some(state) = guard.as_mut() else {
        return;
    };
    if state.anchors_area_width != area_width {
        state.anchors.clear();
        state.settlement.reset();
        state.anchors_area_width = area_width;
    }
    let settled = state.settlement.observe(margins, area_width);
    // A scroll moves content under resident widgets just like streaming does,
    // so it counts as churn for a short grace period after the last change.
    if state.last_scroll_top != Some(margins.scroll_top) {
        if state.last_scroll_top.is_some() {
            state.last_scroll_change = Some(Instant::now());
        }
        state.last_scroll_top = Some(margins.scroll_top);
    }
    margins.content_churning |= state
        .last_scroll_change
        .is_some_and(|at| at.elapsed() < SCROLL_CHURN_GRACE);
    // Settlement keeps new widgets off content that is still re-rendering,
    // but an idle client draws one frame per state change, so an idle layout
    // change never accumulated settle frames and the Overview could not
    // re-home until unrelated activity redrew. When nothing churns, the
    // current widths are already final.
    if !margins.content_churning {
        return;
    }
    intersect_widths(&mut margins.right_reliable, &settled.right);
    if margins.centered {
        intersect_widths(&mut margins.left_reliable, &settled.left);
    }
}

/// Per-row minimum of `dst` and `src`. If `dst` is empty (no look-ahead
/// profile), it becomes `src` so settlement still gates docking on its own.
fn intersect_widths(dst: &mut Vec<u16>, src: &[u16]) {
    if dst.is_empty() {
        *dst = src.to_vec();
        return;
    }
    for (row, d) in dst.iter_mut().enumerate() {
        *d = (*d).min(src.get(row).copied().unwrap_or(0));
    }
}

/// Calculate widget placements for multiple widgets
/// Returns a list of placements for widgets that fit
pub fn calculate_placements(
    messages_area: Rect,
    margins: &Margins,
    data: &InfoWidgetData,
) -> Vec<WidgetPlacement> {
    let mut guard = get_or_init_state();
    let state = match guard.as_mut() {
        Some(s) => s,
        None => return Vec::new(),
    };

    let outcome = calculate_placements_with_cloud_reflow(
        messages_area,
        margins,
        data,
        state.enabled,
        &state.anchors,
        Some(&mut state.retry_memo),
    );
    state.anchors = outcome.anchors;
    state.placements = outcome.visible.clone();
    if swarm_dock_engaged(state) {
        state.swarm_dock_last_engaged = Some(Instant::now());
    }
    outcome.visible
}

/// How long after a scroll the transcript still counts as moving for resident
/// widgets: a covered slot during or just after a scroll is waited out in
/// place rather than re-homed.
const SCROLL_CHURN_GRACE: Duration = Duration::from_millis(1500);

/// How long the inline swarm strip keeps standing down after the SwarmStatus
/// dock disengages. The dock's placement naturally churns while content
/// streams past it (hidden-in-place blinks, anchor abandonment, re-homing a
/// few frames later). Each strip appearance adds a row to the bottom chrome
/// and shoves the whole transcript up, so reacting instantly turns that churn
/// into visible up/down flicker. Standing down through a short linger converts
/// the churn into "strip stays hidden"; a genuine dock removal only delays the
/// strip's return by this much, once.
#[cfg_attr(not(test), allow(dead_code))]
const SWARM_STRIP_STAND_DOWN_LINGER: Duration = Duration::from_millis(2000);

/// Whether the SwarmStatus dock widget is engaged: either actually placed, or
/// hidden-in-place behind a live anchor (a wide transcript line is momentarily
/// covering its slot and it will pop back into the same spot).
fn swarm_dock_engaged(state: &WidgetsState) -> bool {
    state.enabled
        && (state
            .placements
            .iter()
            .any(|p| p.kind == WidgetKind::SwarmStatus)
            || state
                .anchors
                .iter()
                .any(|a| a.placement.kind == WidgetKind::SwarmStatus))
}

/// Whether the inline swarm strip (above the status line) should stand down
/// because the SwarmStatus dock widget (margin HUD) is showing - or was very
/// recently showing - the same agents.
///
/// The strip is built before widget placement runs each frame, so this checks
/// the previous frame's state, like [`widget_visible_facts`]. Engagement
/// includes hidden-in-place anchors, and disengagement is debounced by
/// [`SWARM_STRIP_STAND_DOWN_LINGER`]: both exist so the dock's frame-to-frame
/// placement churn cannot toggle the strip row on and off, which resizes the
/// bottom chrome and makes the whole transcript jump up and down (flicker).
/// One frame of overlap when the dock first appears is visually harmless.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn swarm_strip_stands_down_for_dock() -> bool {
    let guard = get_or_init_state();
    let Some(state) = guard.as_ref() else {
        return false;
    };
    if swarm_dock_engaged(state) {
        return true;
    }
    state
        .swarm_dock_last_engaged
        .is_some_and(|at| at.elapsed() < SWARM_STRIP_STAND_DOWN_LINGER)
}

/// Forget the per-frame placement/anchor state because the widget render pass
/// was skipped this frame (idle donut takeover, or no widget data at all).
/// Without this, `state.placements` keeps reporting widgets from the last
/// widget-bearing frame: the swarm strip would stand down for a dock that is
/// no longer drawn, leaving the managed agents visible nowhere.
pub(crate) fn note_widget_pass_skipped() {
    let mut guard = get_or_init_state();
    if let Some(state) = guard.as_mut() {
        state.placements.clear();
        state.anchors.clear();
        state.swarm_dock_last_engaged = None;
    }
}

/// Clear the remembered per-frame widget placements (and anchors). Tests that
/// assert on placement-dependent behavior (e.g. the swarm strip standing down
/// while the dock is visible) call this so state from earlier tests in the
/// same process cannot leak into their frame.
///
/// Also clears the settlement tracker and the scroll-churn bookkeeping: a
/// preceding test that scrolled leaves `last_scroll_change` fresh, so this
/// test's frames render with `content_churning` true for the next 1.5s of
/// wall clock. During churn, Phase 2 docks only on rows the (global)
/// settlement profile considers settled, and entries keyed by transcript
/// lines were reset by the previous test's different content - so the dock
/// profile collapses to whatever pocket happens to overlap settled rows.
/// That starves taller docks (Changes) while short ones (Runtime) still
/// place, frame content that depends on the wall clock, i.e. exactly the
/// nondeterminism this helper exists to prevent.
#[cfg(test)]
pub(crate) fn clear_widget_placements_for_tests() {
    let mut guard = get_or_init_state();
    if let Some(state) = guard.as_mut() {
        state.placements.clear();
        state.anchors.clear();
        state.settlement.reset();
        state.anchors_area_width = 0;
        state.last_scroll_top = None;
        state.last_scroll_change = None;
        state.swarm_dock_last_engaged = None;
    }
}

/// Calculate the height needed for a specific widget type
pub(crate) fn calculate_widget_height(
    kind: WidgetKind,
    data: &InfoWidgetData,
    width: u16,
    max_height: u16,
) -> u16 {
    calculate_widget_height_impl(kind, data, width, max_height, None)
}

/// Same height contract as [`calculate_widget_height`], reusing the
/// pass-wide Overview section memo so hot-path callers stop rebuilding
/// it per probe. Pass-threaded callers use this; the public entry point
/// falls back to computing the heights inline.
pub(crate) fn calculate_widget_height_with_sections(
    kind: WidgetKind,
    data: &InfoWidgetData,
    width: u16,
    max_height: u16,
    sections: &super::info_widget_overview::SectionHeights,
) -> u16 {
    calculate_widget_height_impl(kind, data, width, max_height, Some(sections))
}

fn calculate_widget_height_impl(
    kind: WidgetKind,
    data: &InfoWidgetData,
    width: u16,
    max_height: u16,
    sections: Option<&super::info_widget_overview::SectionHeights>,
) -> u16 {
    let inner_width = width.saturating_sub(2) as usize;
    let border_height = 2u16;

    let content_height = match kind {
        WidgetKind::WorkspaceMap => {
            if data.workspace_rows.is_empty() {
                return 0;
            }
            let (_preferred_w, preferred_h) =
                super::workspace_map_widget::preferred_size(&data.workspace_rows);
            preferred_h.min(max_height.saturating_sub(border_height))
        }
        WidgetKind::Overview => {
            // No section height helper reads memory_info or diagrams (they
            // live in their own widgets), so measuring `data` directly
            // matches the memory-stripped render view without cloning it.
            let compact = match sections {
                // Pass-wide memo: the section heights only depend on
                // (data, inner width), exactly this probe's inputs.
                Some(sections) if sections.width() as usize == inner_width => sections.total(),
                _ => compact_overview_height(data, inner_width as u16),
            };
            if compact == 0 {
                return 0;
            }
            let inner_h = max_height.saturating_sub(border_height);
            if compact <= inner_h {
                return compact + border_height;
            }
            // Taller than the pocket even compact: keep the Overview (it
            // merges usage limits and changes) and let the renderer
            // truncate; sections are importance-ordered, the tail goes.
            if inner_h
                < WidgetKind::Overview
                    .min_height()
                    .saturating_sub(border_height)
            {
                return 0;
            }
            max_height
        }
        WidgetKind::Diagrams => {
            if data.diagrams.is_empty() {
                return 0;
            }
            // Use the full available height so the image fills the panel
            max_height.saturating_sub(border_height)
        }
        // Text widgets: the height is whatever the body actually renders at
        // the full available height, so estimate and render can never drift.
        _ => {
            // Rendering is permissive (e.g. the swarm widget still draws a
            // session list), but layout only admits widgets with data.
            if !data.has_data_for(kind) {
                return 0;
            }
            let inner = Rect::new(
                0,
                0,
                width.saturating_sub(2),
                max_height.saturating_sub(border_height),
            );
            let framed = render_widget_content(kind, data, inner);
            if framed.is_empty() {
                return 0;
            }
            framed.lines.len() as u16
        }
    };

    let total = content_height + border_height;
    total.min(max_height)
}

/// Legacy API for backwards compatibility - will be removed
/// Calculate the widget layout based on available space
/// Returns the Rect where the widget should be drawn, or None if it shouldn't show
#[deprecated(note = "Use calculate_placements instead")]
pub fn calculate_layout(
    messages_area: Rect,
    free_widths: &[u16],
    data: &InfoWidgetData,
) -> Option<Rect> {
    let margins = Margins {
        right_widths: free_widths.to_vec(),
        left_widths: Vec::new(),
        centered: false,
        ..Default::default()
    };
    let placements = calculate_placements(messages_area, &margins, data);
    placements.first().map(|p| p.rect)
}

/// Render all placed widgets
pub fn render_all(frame: &mut Frame, placements: &[WidgetPlacement], data: &InfoWidgetData) {
    for placement in placements {
        render_single_widget(frame, placement, data);
    }
}

/// Shrink a text widget's box so its bottom border hugs the rendered body.
/// The slot can be taller than the body (Overview reserves its tallest page,
/// and resident slots never shrink), which used to leave blank rows inside the
/// border. The top edge stays put so the widget does not jump.
fn tight_rects(rect: Rect, inner: Rect, body_lines: usize) -> (Rect, Rect) {
    let body = (body_lines.min(inner.height as usize)) as u16;
    if body == 0 || body >= inner.height {
        return (rect, inner);
    }
    let trim = inner.height - body;
    (
        Rect {
            height: rect.height - trim,
            ..rect
        },
        Rect {
            height: body,
            ..inner
        },
    )
}

/// Render a single widget at its placement
fn render_single_widget(frame: &mut Frame, placement: &WidgetPlacement, data: &InfoWidgetData) {
    let rect = placement.rect;

    // Semi-transparent looking border (using dim colors)
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(rgb(70, 70, 80)).dim());
    let inner = block.inner(rect);

    // Diagrams need special handling - render image instead of text
    if placement.kind == WidgetKind::Diagrams {
        let chrome = Framed::default()
            .title(frame::label("◇ Diagram"))
            .footer(frame::dim(diagram_footer(data)));
        frame.render_widget(chrome.apply(block, rect.width), rect);
        render_diagrams_widget(frame, inner, data);
        return;
    }
    if placement.kind == WidgetKind::Overview {
        let Some(framed) = render_overview_framed(data, inner) else {
            return;
        };
        let (rect, inner) = tight_rects(rect, inner, framed.lines.len());
        frame.render_widget(framed.apply(block, rect.width), rect);
        frame.render_widget(Paragraph::new(framed.lines), inner);
        return;
    }
    if placement.kind == WidgetKind::WorkspaceMap {
        if data.workspace_rows.is_empty() || inner.width == 0 || inner.height == 0 {
            return;
        }
        let chrome = Framed::default()
            .title(frame::label("Workspace"))
            .footer(frame::dim(workspace_footer(data)));
        frame.render_widget(chrome.apply(block, rect.width), rect);
        super::workspace_map_widget::render_workspace_map(
            frame.buffer_mut(),
            inner,
            &data.workspace_rows,
            data.workspace_animation_tick,
        );
        return;
    }
    let framed = render_widget_content(placement.kind, data, inner);
    if framed.is_empty() {
        return;
    }
    let (rect, inner) = tight_rects(rect, inner, framed.lines.len());
    frame.render_widget(framed.apply(block, rect.width), rect);
    frame.render_widget(Paragraph::new(framed.lines), inner);
}

fn diagram_footer(data: &InfoWidgetData) -> String {
    let Some(diagram) = data.diagrams.first() else {
        return "image pending".into();
    };
    let dimensions = format!("{}×{}", diagram.width, diagram.height);
    if data.diagrams.len() > 1 {
        format!("{dimensions} · 1/{}", data.diagrams.len())
    } else {
        dimensions
    }
}

fn workspace_footer(data: &InfoWidgetData) -> String {
    use super::workspace_map::WorkspaceSessionVisualState;
    let (count, running) = data
        .workspace_rows
        .iter()
        .flat_map(|row| &row.sessions)
        .fold((0, 0), |(count, running), session| {
            (
                count + 1,
                running + usize::from(session.state == WorkspaceSessionVisualState::Running),
            )
        });
    let noun = if count == 1 { "session" } else { "sessions" };
    if running > 0 {
        format!("{count} {noun} · {running} running")
    } else {
        format!("{count} {noun}")
    }
}

/// Token headroom complements the status line's context percentage rather
/// than relabeling the Overview or repeating one of its detail rows.
fn overview_footer(data: &InfoWidgetData) -> String {
    if data.context_info_stale {
        return "context syncing".into();
    }
    let used = data.observed_context_tokens.or_else(|| {
        data.context_info
            .as_ref()
            .filter(|info| info.total_chars > 0)
            .map(|info| info.estimated_tokens() as u64)
    });
    match (used, data.context_limit) {
        (Some(used), Some(limit)) => {
            let left = (limit as u64).saturating_sub(used);
            let estimate = if data.observed_context_tokens.is_none() {
                "~"
            } else {
                ""
            };
            format!(
                "{}{estimate}{} ctx left",
                if data.historical_context {
                    "saved "
                } else {
                    ""
                },
                crate::kv_cache_monitor::format_token_count(left)
            )
        }
        _ => "context not reported".into(),
    }
}

/// Render mermaid diagrams widget (renders images, not text)
fn render_diagrams_widget(frame: &mut Frame, inner: Rect, data: &InfoWidgetData) {
    if data.diagrams.is_empty() {
        return;
    }

    // For now, just render the first/most recent diagram
    // Could add pagination later for multiple diagrams
    let diagram = &data.diagrams[0];

    // Scale up as well as down so margin diagrams use the whole widget instead
    // of appearing as a small top-left crop in a large panel.
    super::mermaid::render_image_widget_scale(diagram.hash, inner, frame.buffer_mut(), false);
}

/// Overview: the rotating multi-section page. Border layout: `Overview` or
/// the focused page's name top-left, page dots bottom-right.
fn render_overview_framed(data: &InfoWidgetData, inner: Rect) -> Option<Framed> {
    if inner.width == 0 || inner.height == 0 {
        return None;
    }

    let mut overview = data.clone();
    // Keep memory graph and diagram visuals in dedicated widgets.
    overview.memory_info = None;
    overview.diagrams.clear();

    let mut layout = compute_page_layout(&overview, inner.width as usize, inner.height);
    if layout.pages.is_empty() {
        // The slot is shorter than even the compact page (its content grew
        // after placement and there was no room to grow the slot). Show the
        // compact page truncated rather than nothing: an anchored widget that
        // renders empty also keeps its slot, so it would stay invisible.
        let full = compute_page_layout(&overview, inner.width as usize, u16::MAX);
        if let Some(compact) = full
            .pages
            .iter()
            .find(|page| page.kind == InfoPageKind::CompactOnly)
            .copied()
            .or_else(|| full.pages.first().copied())
        {
            layout.pages = vec![compact];
            layout.max_page_height = inner.height;
            layout.show_dots = false;
        }
    }
    if layout.pages.is_empty() || layout.max_page_height == 0 {
        return None;
    }

    let mut guard = get_or_init_state();
    let state = guard.as_mut()?;
    let widget_state = state.widget_states.entry(WidgetKind::Overview).or_default();

    if layout.pages.len() > 1 {
        let now = Instant::now();
        let should_advance = widget_state
            .last_page_switch
            .map(|last| now.duration_since(last).as_secs() >= PAGE_SWITCH_SECONDS)
            .unwrap_or(true);
        if should_advance {
            widget_state.page_index = (widget_state.page_index + 1) % layout.pages.len();
            widget_state.last_page_switch = Some(now);
        }
    } else {
        widget_state.page_index = 0;
        widget_state.last_page_switch = None;
    }

    let page_index = widget_state.page_index.min(layout.pages.len() - 1);
    drop(guard);
    let page = layout.pages[page_index];
    let mut lines = render_page(page.kind, &overview, inner);

    // If the page rendered no content, bail out to avoid an empty box
    if lines.is_empty() {
        return None;
    }
    lines.truncate(inner.height as usize);

    let title = "Overview";
    let mut framed = Framed::body(lines).title(frame::label(title));
    // The Changes section marks agent-edited files; explain the dot here since
    // compact sections have no border of their own. Page dots keep the right.
    if let Some(legend) = changes_legend(data, inner.height) {
        framed = framed.footer(legend);
    }
    if layout.show_dots {
        let mut dots: Vec<Span<'static>> = Vec::new();
        for i in 0..layout.pages.len() {
            if i > 0 {
                dots.push(Span::raw(" "));
            }
            if i == page_index {
                dots.push(Span::styled("●", Style::default().fg(rgb(170, 170, 180))));
            } else {
                dots.push(Span::styled("○", Style::default().fg(rgb(100, 100, 110))));
            }
        }
        framed = framed.footer_right(Line::from(dots));
    }
    Some(framed.footer_if_empty(frame::dim(overview_footer(data))))
}
#[cfg(test)]
#[derive(Debug, Clone)]
struct MemorySubgraph {
    nodes: Vec<GraphNode>,
    _edges: Vec<GraphEdge>,
}
#[cfg(test)]
fn select_contextual_subgraph(
    info: &MemoryInfo,
    max_nodes: usize,
    max_edges: usize,
) -> Option<MemorySubgraph> {
    if info.graph_nodes.is_empty() || max_nodes == 0 {
        return None;
    }
    let node_count = info.graph_nodes.len();
    let center_idx = pick_subgraph_center(info)?;
    let mut neighbors: Vec<Vec<(usize, usize)>> = vec![Vec::new(); node_count];
    for (edge_idx, edge) in info.graph_edges.iter().enumerate() {
        if edge.source >= node_count || edge.target >= node_count {
            continue;
        }
        neighbors[edge.source].push((edge.target, edge_idx));
        neighbors[edge.target].push((edge.source, edge_idx));
    }
    let mut selected = Vec::with_capacity(max_nodes.min(node_count));
    let mut selected_set: HashSet<usize> = HashSet::new();
    let mut queue = std::collections::VecDeque::new();
    selected.push(center_idx);
    selected_set.insert(center_idx);
    queue.push_back(center_idx);
    while let Some(current) = queue.pop_front() {
        if selected.len() >= max_nodes {
            break;
        }
        let mut ranked = neighbors[current].clone();
        ranked.sort_by(|(a_idx, a_edge), (b_idx, b_edge)| {
            edge_kind_priority(&info.graph_edges[*b_edge].kind)
                .cmp(&edge_kind_priority(&info.graph_edges[*a_edge].kind))
                .then_with(|| {
                    graph_node_score(&info.graph_nodes[*b_idx])
                        .partial_cmp(&graph_node_score(&info.graph_nodes[*a_idx]))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a_idx.cmp(b_idx))
        });
        for (next_idx, _) in ranked {
            if selected.len() >= max_nodes {
                break;
            }
            if selected_set.insert(next_idx) {
                selected.push(next_idx);
                queue.push_back(next_idx);
            }
        }
    }

    if selected.len() < max_nodes {
        let mut remaining: Vec<usize> = (0..node_count)
            .filter(|idx| !selected_set.contains(idx))
            .collect();
        remaining.sort_by(|a, b| {
            graph_node_score(&info.graph_nodes[*b])
                .partial_cmp(&graph_node_score(&info.graph_nodes[*a]))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.cmp(b))
        });
        for idx in remaining {
            if selected.len() >= max_nodes {
                break;
            }
            selected_set.insert(idx);
            selected.push(idx);
        }
    }

    let mut old_to_new = HashMap::new();
    let mut sub_nodes = Vec::with_capacity(selected.len());
    for (new_idx, old_idx) in selected.iter().copied().enumerate() {
        old_to_new.insert(old_idx, new_idx);
        sub_nodes.push(info.graph_nodes[old_idx].clone());
    }

    let center_new = old_to_new.get(&center_idx).copied().unwrap_or(0);
    let mut dedup: HashSet<(usize, usize, String)> = HashSet::new();
    let mut sub_edges: Vec<GraphEdge> = info
        .graph_edges
        .iter()
        .filter_map(|edge| {
            let source = *old_to_new.get(&edge.source)?;
            let target = *old_to_new.get(&edge.target)?;
            if source == target {
                return None;
            }
            if !dedup.insert((source, target, edge.kind.clone())) {
                return None;
            }
            Some(GraphEdge {
                source,
                target,
                kind: edge.kind.clone(),
            })
        })
        .collect();

    sub_edges.sort_by(|a, b| {
        let a_center = a.source == center_new || a.target == center_new;
        let b_center = b.source == center_new || b.target == center_new;
        b_center
            .cmp(&a_center)
            .then_with(|| edge_kind_priority(&b.kind).cmp(&edge_kind_priority(&a.kind)))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.target.cmp(&b.target))
    });
    if sub_edges.len() > max_edges {
        sub_edges.truncate(max_edges);
    }

    Some(MemorySubgraph {
        nodes: sub_nodes,
        _edges: sub_edges,
    })
}

#[cfg(test)]
fn pick_subgraph_center(info: &MemoryInfo) -> Option<usize> {
    let mut best_idx: Option<usize> = None;
    let mut best_score: f32 = -1.0;

    for (idx, node) in info.graph_nodes.iter().enumerate() {
        let mut score = graph_node_score(node);
        if node.kind == "tag" || node.kind == "cluster" {
            score -= 0.75;
        }
        if !node.is_active {
            score -= 1.0;
        }
        if score > best_score {
            best_score = score;
            best_idx = Some(idx);
        }
    }

    best_idx
}

#[cfg(test)]
fn edge_kind_priority(kind: &str) -> u8 {
    match kind {
        "contradicts" => 6,
        "supersedes" => 5,
        "derived_from" => 4,
        "relates_to" => 3,
        "in_cluster" => 2,
        "has_tag" => 1,
        _ => 1,
    }
}

/// Render content for a specific widget type: body rows plus border text.
fn render_widget_content(kind: WidgetKind, data: &InfoWidgetData, inner: Rect) -> Framed {
    let framed = match kind {
        // Image/map/paged widgets are handled specially in render_single_widget.
        WidgetKind::Diagrams | WidgetKind::WorkspaceMap | WidgetKind::Overview => {
            return Framed::default();
        }
        WidgetKind::MemoryActivity => render_memory_widget(data, inner),
        WidgetKind::SwarmStatus => render_swarm_widget(data, inner),
        WidgetKind::BackgroundTasks => render_background_widget(data, inner),
        WidgetKind::Compaction => render_compaction_widget(data, inner),
        WidgetKind::AmbientMode => render_ambient_widget(data, inner),
        WidgetKind::UsageLimits if super::info_widget_overview::startup_usage_pending(data) => {
            Framed::body(
                startup_usage_lines(inner.width)
                    .into_iter()
                    .skip(1)
                    .collect(),
            )
            .title(frame::label("OpenAI limits"))
            .footer(frame::dim("first snapshot"))
        }
        WidgetKind::UsageLimits => render_usage_widget(data, inner),
        WidgetKind::KvCache => render_kv_cache_widget(data, inner),
        WidgetKind::ModelInfo => render_model_widget(data, inner),
        WidgetKind::Tips => render_tips_widget(inner),
        WidgetKind::GitStatus => render_changes_framed(data, inner),
        WidgetKind::CloudVm => super::info_widget_cloud::render_cloud_widget(data, inner),
        WidgetKind::CloudDirectories => {
            super::info_widget_cloud_directories::render_cloud_directories(data, inner)
        }
        WidgetKind::Commits => render_commits_widget(data, inner),
    };
    framed.settle()
}

fn render_compaction_widget(data: &InfoWidgetData, inner: Rect) -> Framed {
    let Some(info) = data.compaction_info.as_ref() else {
        return Framed::default();
    };
    let title_color = if info.is_compacting {
        rgb(255, 220, 140)
    } else {
        rgb(110, 210, 140)
    };
    let status = if info.is_compacting {
        "compacting"
    } else {
        "compacted"
    };
    let summary_tokens = (info.summary_chars / crate::compaction::CHARS_PER_TOKEN)
        .max(usize::from(info.summary_chars > 0));
    let detail = format!(
        "{} old · {} active",
        info.compacted_messages, info.active_messages
    );
    let summary = format!(
        "~{} tok",
        crate::kv_cache_monitor::format_token_count(summary_tokens as u64)
    );
    let footer = if info.mode.trim().is_empty() {
        summary
    } else {
        format!("{summary} · {}", info.mode.trim())
    };
    Framed::body(vec![Line::from(Span::styled(
        clip(&detail, inner.width as usize),
        Style::default().fg(rgb(180, 180, 190)),
    ))])
    .title(Line::from(vec![
        frame::label("Compaction "),
        Span::styled(status, Style::default().fg(title_color).bold()),
    ]))
    .footer(frame::dim(footer))
}

#[path = "info_widget_cache.rs"]
mod cache_render;
use cache_render::render_kv_cache_widget;

/// Render ambient mode status widget
fn render_ambient_widget(data: &InfoWidgetData, inner: Rect) -> Framed {
    let Some(info) = &data.ambient_info else {
        return Framed::default();
    };
    if !info.show_widget {
        return Framed::default();
    }

    let mut lines: Vec<Line> = Vec::new();
    let dim = rgb(100, 100, 110);
    let label_color = rgb(140, 140, 150);
    let max_w = inner.width.saturating_sub(2) as usize;
    let next_due = if matches!(info.status, AmbientStatus::Disabled) && info.reminder_count > 0 {
        info.next_reminder_wake.as_ref()
    } else {
        info.next_wake.as_ref()
    };
    let budget = info.budget_percent.filter(|pct| pct.is_finite());
    let schedule_in_footer = budget.is_none();
    let last_run_in_footer = schedule_in_footer && next_due.is_none();

    // Status line with icon
    let (icon, status_text, status_color) = match &info.status {
        AmbientStatus::Idle => ("○", "Idle".to_string(), rgb(120, 120, 130)),
        AmbientStatus::Running { detail } => {
            ("●", format!("Running: {}", detail), rgb(100, 200, 100))
        }
        AmbientStatus::Scheduled { .. } => {
            ("◐", "Waiting for next run".to_string(), rgb(140, 180, 255))
        }
        AmbientStatus::Paused { reason } => (
            "⏸",
            format!(
                "Paused: {}",
                clip(reason, inner.width.saturating_sub(12) as usize)
            ),
            rgb(255, 200, 100),
        ),
        AmbientStatus::Disabled if info.reminder_count > 0 => (
            "⏰",
            "Scheduled tasks active".to_string(),
            rgb(140, 180, 255),
        ),
        AmbientStatus::Disabled => ("○", "Not running".to_string(), dim),
    };

    // Status is the headline: it lives on the top border.
    let title = Line::from(vec![
        Span::styled(format!("{} ", icon), Style::default().fg(status_color)),
        Span::styled(status_text, Style::default().fg(rgb(180, 180, 190)).bold()),
    ]);

    // Scheduled tasks count
    let queue_count = if matches!(info.status, AmbientStatus::Disabled) && info.reminder_count > 0 {
        info.reminder_count
    } else {
        info.queue_count
    };
    let queue_preview = if matches!(info.status, AmbientStatus::Disabled) && info.reminder_count > 0
    {
        info.next_reminder_preview.as_ref()
    } else {
        info.next_queue_preview.as_ref()
    };

    if queue_count > 0 {
        let count_text =
            if matches!(info.status, AmbientStatus::Disabled) && info.reminder_count > 0 {
                if queue_count == 1 {
                    "1 scheduled task".to_string()
                } else {
                    format!("{} scheduled tasks", queue_count)
                }
            } else if queue_count == 1 {
                "1 task queued".to_string()
            } else {
                format!("{} tasks queued", queue_count)
            };
        let mut spans = vec![Span::styled(count_text, Style::default().fg(label_color))];
        if let Some(preview) = queue_preview {
            spans.push(Span::styled(
                clip(&format!(" ({})", preview), max_w.saturating_sub(16)),
                Style::default().fg(dim),
            ));
        }
        lines.push(Line::from(spans));
    }

    // Last run
    if let Some(ref ago) = info.last_run_ago {
        let mut spans = if last_run_in_footer {
            Vec::new()
        } else {
            vec![Span::styled(
                format!("Ran {}", ago),
                Style::default().fg(label_color),
            )]
        };
        if let Some(ref summary) = info.last_summary {
            let remaining = if last_run_in_footer {
                max_w
            } else {
                max_w.saturating_sub(4 + ago.len())
            };
            if remaining > 5 {
                spans.push(Span::styled(
                    clip(
                        &if last_run_in_footer {
                            summary.clone()
                        } else {
                            format!(" - {}", summary)
                        },
                        remaining,
                    ),
                    Style::default().fg(dim),
                ));
            }
        }
        if !spans.is_empty() {
            lines.push(Line::from(spans));
        }
    }

    // Next scheduled run
    if let Some(next) = next_due.filter(|_| !schedule_in_footer) {
        let prefix = if matches!(info.status, AmbientStatus::Disabled) && info.reminder_count > 0 {
            "Next scheduled task"
        } else {
            "Next run"
        };
        lines.push(Line::from(vec![Span::styled(
            format!("{} {}", prefix, next),
            Style::default().fg(label_color),
        )]));
    }

    let mut framed = Framed::body(lines).title(title);

    // Budget meter rides the bottom border.
    if let Some(budget) = budget {
        let pct = (budget * 100.0).round().clamp(0.0, 100.0) as u8;
        framed = framed.footer_right(render_usage_limit_bar(
            "budget",
            100 - pct,
            pct,
            None,
            inner.width,
            false,
        ));
    } else if let Some(next) = next_due {
        framed = framed.footer(frame::dim(format!("next {next}")));
    } else if let Some(ago) = &info.last_run_ago {
        framed = framed.footer(frame::dim(format!("ran {ago}")));
    } else {
        framed = framed.footer(frame::dim("no run recorded"));
    }

    framed
}

/// Legacy render function - kept for backwards compatibility
/// Renders the first available widget at the given rect
#[deprecated(note = "Use render_all instead")]
pub fn render(frame: &mut Frame, rect: Rect, data: &InfoWidgetData) {
    // Just render as the first available widget type
    let available = data.available_widgets();
    if available.is_empty() {
        return;
    }

    // Create a temporary placement for the first widget
    let placement = WidgetPlacement {
        kind: available[0],
        rect,
        side: Side::Right,
    };
    render_single_widget(frame, &placement, data);
}

fn render_page(kind: InfoPageKind, data: &InfoWidgetData, inner: Rect) -> Vec<Line<'static>> {
    // One clock per page render: the commits section derives freshness from
    // `now`, and a single read keeps ages from straddling a boundary mid-render.
    let now = now_secs();
    let _ = kind; // single page kind; kept for the layout's page contract
    render_sections(data, inner, now)
}

pub(super) fn startup_usage_lines(width: u16) -> Vec<Line<'static>> {
    ["OpenAI limits", "Loading…"]
        .into_iter()
        .map(|text| {
            Line::from(Span::styled(
                clip(text, width as usize),
                Style::default().fg(rgb(140, 140, 150)),
            ))
        })
        .collect()
}

fn render_sections(data: &InfoWidgetData, inner: Rect, now: i64) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();

    // Section order follows the session's information flow: where (project)
    // → who (models) → cost (session spend) → reuse (KV) → identity (session)
    // → plan state (todos) → limits (usage) → context hygiene (compaction)
    // → knowledge (memory) → work products (git) → helpers (agents) → the
    // plan itself (todo list). Context % and agent-edited markers live on the
    // overscroll status line and Changes widget, never repeated here.

    // 1. Project: directory + branch.
    lines.extend(render_project_row(data, inner.width));

    // 2. Models: default, swarm, memory (name + effort each). Tier, tok/s,
    // and session identity moved to their own sections below, so the model
    // rows render without them.
    lines.extend(model::render_model_info_overview(data, inner));

    // 3. Session spend fallback: cost + tokens in/out + average tok/s.
    // Cost-based usage rows already carry these facts, so the row renders
    // only when the usage section does not (tokens appear exactly once).
    if !super::info_widget_overview::usage_carries_session_spend(data) {
        lines.extend(render_session_usage_row(data, inner.width));
    }

    // 4. KV cache: one line (avg / last / session totals).
    lines.extend(render_kv_cache_one_line(data, inner.width));

    // 5. Session identity: name + session count.
    lines.extend(render_session_identity_row(data, inner.width));

    // 6. Todo counts (compact: one row).
    lines.extend(render_todos_summary_row(data, inner.width));

    // 6b. Background tasks: one row (running count + newest task label),
    // so the panel keeps task visibility without the standalone list.
    lines.extend(render_background_summary_row(data, inner.width));

    // 7. Service tier + usage limits bars, when available. Cost-based usage
    // rows also carry the session's avg tok/s, and the separate spend row
    // above is suppressed, so the tokens facts appear exactly once.
    lines.extend(render_service_tier_row(data, inner.width));

    // 7b. MCP servers: one joined row when it fits, otherwise a header plus
    // one row per server. A session with only MCP servers connected still
    // shows the overview (see `has_data_for`).
    if !data.mcp_servers.is_empty() {
        lines.extend(render_mcp_servers_line(&data.mcp_servers, inner.width));
    }
    lines.extend(super::info_widget_overview::render_overview_usage(
        data,
        inner.width,
    ));

    // 8. Compaction: one line, same detail the standalone widget carries.
    if let Some(info) = data.compaction_info.as_ref() {
        let summary_tokens = (info.summary_chars / crate::compaction::CHARS_PER_TOKEN)
            .max(usize::from(info.summary_chars > 0));
        let detail = format!(
            "Compaction {} · {} old · {} active · ~{} summary tok · {}",
            if info.is_compacting {
                "compacting"
            } else {
                "compacted"
            },
            info.compacted_messages,
            info.active_messages,
            summary_tokens,
            info.mode
        );
        let color = if info.is_compacting {
            rgb(255, 220, 140)
        } else {
            rgb(110, 210, 140)
        };
        let compaction_line = icon_row("🗜", color, &detail, rgb(180, 180, 190), inner.width);
        lines.push(frame::fit(&compaction_line, inner.width as usize).unwrap_or_default());
    }

    // 9. Memory list: newest stored previews, capped.
    lines.extend(render_memory_list(data, inner.width));

    // 10. Git: unpushed commits (+/- summed), dirty tree (+/-), total commits.
    lines.extend(render_git_summary_rows(data, inner.width, now));

    // 11. Working swarm agent names, capped.
    lines.extend(render_swarm_agent_names(data, inner.width));

    // 12. Todo list at the end: items with status markers, capped.
    lines.extend(render_todo_list(data, inner.width));

    lines.extend(super::info_widget_cloud::render_cloud_summary(
        data,
        inner.width,
    ));

    lines
}

pub(crate) fn render_mcp_servers_line(
    servers: &[(String, usize)],
    width: u16,
) -> Vec<Line<'static>> {
    let w = width as usize;
    let full_parts: Vec<String> = servers
        .iter()
        .map(|(name, count)| {
            if *count > 0 {
                format!("{} ({} tools)", name, count)
            } else {
                format!("{} (...)", name)
            }
        })
        .collect();
    let full = format!("mcp: {}", full_parts.join(", "));
    if UnicodeWidthStr::width(full.as_str()) <= w {
        return vec![Line::from(Span::styled(
            full,
            Style::default().fg(rgb(100, 180, 220)),
        ))];
    }
    // Try compact single line
    let short_parts: Vec<String> = servers
        .iter()
        .map(|(name, count)| {
            if *count > 0 {
                format!("{}({})", name, count)
            } else {
                format!("{}(…)", name)
            }
        })
        .collect();
    let short = format!("mcp: {}", short_parts.join(" "));
    if UnicodeWidthStr::width(short.as_str()) <= w {
        return vec![Line::from(Span::styled(
            short,
            Style::default().fg(rgb(100, 180, 220)),
        ))];
    }
    // Multi-line: header + one server per line
    let mut lines = vec![Line::from(Span::styled(
        truncate_cells(&format!("mcp: {} servers", servers.len()), w),
        Style::default().fg(rgb(100, 180, 220)),
    ))];
    for (name, count) in servers {
        let entry = if *count > 0 {
            format!("  {} ({} tools)", name, count)
        } else {
            format!("  {} (...)", name)
        };
        let entry = truncate_cells(&entry, w);
        lines.push(Line::from(Span::styled(
            entry,
            Style::default().fg(rgb(100, 180, 220)),
        )));
    }
    lines
}

/// One-line icon row shared by the Overview's summary rows. The text budget
/// subtracts the icon prefix's actual cell width (emoji render as 2 cells
/// plus one space), so the row never writes past its border column. A width
/// that cannot even hold the prefix clips to an empty line; a width that
/// fits the text but not text-plus-icon drops the icon instead of truncating
/// the facts (the count matters more than the glyph). The row always keeps
/// its height slot, so estimate and render stay in lockstep.
fn icon_row(
    icon: &str,
    icon_color: Color,
    text: &str,
    text_color: Color,
    width: u16,
) -> Line<'static> {
    let prefix = (unicode_width::UnicodeWidthStr::width(icon) + 1) as u16;
    let text_width = unicode_width::UnicodeWidthStr::width(text) as u16;
    if width < prefix {
        return Line::from("");
    }
    if width < prefix + text_width && text_width <= width {
        return Line::from(Span::styled(
            clip(text, width as usize),
            Style::default().fg(text_color),
        ));
    }
    Line::from(vec![
        Span::styled(format!("{icon} "), Style::default().fg(icon_color)),
        Span::styled(
            clip(text, width.saturating_sub(prefix) as usize),
            Style::default().fg(text_color),
        ),
    ])
}

/// Background tasks as one Overview row: running count plus the newest task
/// label, the same summary the standalone widget's title carries. The dock
/// keeps per-task progress; this row is the panel's "what is running"
/// reminder between the plan counts and the limits rows.
fn render_background_summary_row(data: &InfoWidgetData, width: u16) -> Vec<Line<'static>> {
    let Some(info) = data
        .background_info
        .as_ref()
        .filter(|info| info.has_content())
    else {
        return Vec::new();
    };
    let running = if info.rows.is_empty() {
        info.running_count
    } else {
        info.rows
            .iter()
            .filter(|row| row.status == crate::tui::BackgroundTaskRowStatus::Running)
            .count()
    };
    // Counts only: task names and progress live in the BackgroundTasks dock,
    // so the summary stays one short row even at narrow overview widths.
    let detail = if running == 0 {
        "idle".to_string()
    } else {
        format!("{running} running")
    };
    vec![icon_row(
        "⏳",
        rgb(180, 140, 255),
        &format!("Background · {detail}"),
        rgb(160, 160, 170),
        width,
    )]
}

/// Project row: directory + branch, the session's "where". Status-line
/// semantics kept short so the panel leads with context, not identity facts
/// the line already owns in abbreviated form.
fn render_project_row(data: &InfoWidgetData, width: u16) -> Vec<Line<'static>> {
    let dir = data
        .working_dir
        .as_deref()
        .and_then(non_empty)
        .map(std::path::Path::new)
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned());
    let branch = data
        .git_info
        .as_ref()
        .map(|git| git.branch.as_str())
        .and_then(non_empty);
    let (Some(dir), Some(branch)) = (dir, branch) else {
        return Vec::new();
    };
    vec![icon_row(
        "📁",
        rgb(140, 180, 255),
        &format!("{dir} · {branch}"),
        rgb(180, 180, 190),
        width,
    )]
}

/// Session spend row: cost (when reported) + tokens in/out + average tok/s.
/// OAuth sessions have no cost, so they show tokens and rate only.
fn render_session_usage_row(data: &InfoWidgetData, width: u16) -> Vec<Line<'static>> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(cost) = data
        .session_cost
        .filter(|cost| cost.is_finite() && *cost > 0.0)
    {
        parts.push(format!("${cost:.2}"));
    }
    match (data.session_input_tokens, data.session_output_tokens) {
        (Some(input), Some(output)) => {
            parts.push(format!(
                "{} in / {} out",
                compact_token_count(input),
                compact_token_count(output)
            ));
        }
        (Some(input), None) => parts.push(format!("{} in", compact_token_count(input))),
        (None, Some(output)) => parts.push(format!("{} out", compact_token_count(output))),
        (None, None) => {}
    }
    if let Some(tps) = data
        .avg_tokens_per_second
        .filter(|tps| tps.is_finite() && *tps > 0.0)
    {
        parts.push(format!("{tps:.0} avg tok/s"));
    }
    if parts.is_empty() {
        return Vec::new();
    }
    vec![icon_row(
        "💰",
        rgb(255, 200, 100),
        &parts.join(" · "),
        rgb(180, 180, 190),
        width,
    )]
}

/// Token counts compressed for one row: 12.3k / 1.2M instead of raw digits.
fn compact_token_count(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// KV cache on one line: avg / last / session totals, dropping whatever is
/// missing rather than a fixed three-slot format.
fn render_kv_cache_one_line(data: &InfoWidgetData, width: u16) -> Vec<Line<'static>> {
    let Some(cache) = data.cache_hit_info.as_ref() else {
        return Vec::new();
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(avg) = cache.hit_ratio() {
        parts.push(format!("avg {}%", (avg * 100.0).round() as u32));
    }
    if let Some(last) = cache.last_ratio() {
        parts.push(format!("last {}%", (last * 100.0).round() as u32));
    }
    if cache.read_tokens > 0 || cache.creation_tokens > 0 {
        parts.push(format!(
            "session {}r {}w",
            compact_token_count(cache.read_tokens),
            compact_token_count(cache.creation_tokens)
        ));
    }
    if parts.is_empty() {
        return Vec::new();
    }
    vec![icon_row(
        "🗄",
        rgb(140, 180, 255),
        &parts.join(" · "),
        rgb(180, 180, 190),
        width,
    )]
}

/// Session identity row: name plus sibling-session count when >1.
/// Startup reservation: while `startup_runtime_pending` holds, the row
/// renders a "Loading…" placeholder so the initial remote snapshot (which
/// normally supplies the name and count) replaces it in place instead of
/// pushing later sections down. Never guessed, dropped once pending clears.
fn render_session_identity_row(data: &InfoWidgetData, width: u16) -> Vec<Line<'static>> {
    let name = data.session_name.as_deref().and_then(non_empty);
    let count = data.session_count.filter(|n| *n > 1);
    if name.is_none() && count.is_none() {
        if !data.startup_runtime_pending {
            return Vec::new();
        }
        let line = Line::from(vec![
            Span::styled("◆ ", Style::default().fg(rgb(140, 180, 255))),
            Span::styled("Loading…", Style::default().fg(rgb(140, 140, 150))),
        ]);
        return vec![frame::fit(&line, width as usize).unwrap_or_default()];
    }
    let text = match (name, count) {
        (Some(name), Some(count)) => format!("{name} · {count} sessions"),
        (Some(name), None) => name.to_string(),
        (None, Some(count)) => format!("{count} sessions"),
        (None, None) => unreachable!(),
    };
    vec![icon_row(
        "◆",
        rgb(140, 180, 255),
        &text,
        rgb(180, 180, 190),
        width,
    )]
}

/// Service tier row: the provider-reported tier when it is a real, distinct
/// tier (not "default"). Mirrors the runtime row's short label logic.
/// Startup reservation: while `startup_runtime_pending` holds and no tier
/// arrived yet, keep a "Loading…" row so the initial remote snapshot lands
/// in place; dropped once pending clears.
fn render_service_tier_row(data: &InfoWidgetData, width: u16) -> Vec<Line<'static>> {
    let real = data.service_tier.as_deref().and_then(short_tier_label);
    let Some(tier) = real
        .as_deref()
        .or_else(|| data.startup_runtime_pending.then_some("Loading…"))
    else {
        return Vec::new();
    };
    let line = icon_row("⚡", rgb(200, 140, 255), tier, rgb(200, 140, 255), width);
    // The placeholder row must survive any width, even one where the label
    // cannot fit: the reservation keeps its row, empty if needed.
    if real.is_none() {
        return vec![frame::fit(&line, width as usize).unwrap_or_default()];
    }
    vec![line]
}

/// Short tier label for the Overview row; `None` for default/absent tiers.
/// Reuses the runtime row's confirmation shapes (`tier ← requested ?`,
/// `reported ← requested`) and its short names (`priority` → `fast`), so both
/// surfaces agree on the label.
pub(super) fn short_tier_label(service_tier: &str) -> Option<String> {
    let trimmed = service_tier.trim();
    if trimmed.is_empty() || trimmed == "off" || trimmed == "default" {
        return None;
    }
    if trimmed.contains(" ← ") || trimmed.ends_with(" ?") {
        return Some(trimmed.to_string());
    }
    Some(match trimmed {
        "priority" => "fast tier".to_string(),
        "ultrafast" => "ultrafast tier".to_string(),
        "flex" => "flex tier".to_string(),
        other => format!("{other} tier"),
    })
}

/// Memory counts for the Overview: per-scope active counts, no previews.
/// The producer (helpers.rs) fills one row per scope that is actually used,
/// with the scope's active count as the row's `preview` string, so the
/// renderer sums rows per scope instead of counting rows.
fn render_memory_list(data: &InfoWidgetData, width: u16) -> Vec<Line<'static>> {
    if data.memory_items.is_empty() {
        return Vec::new();
    }
    let mut project = 0usize;
    let mut global = 0usize;
    for row in &data.memory_items {
        let count = row.preview.trim().parse::<usize>().unwrap_or(1);
        match row.scope {
            MemoryScope::Project => project += count,
            MemoryScope::Global => global += count,
        }
    }
    let mut parts: Vec<String> = Vec::new();
    if project > 0 {
        parts.push(format!("{project} project"));
    }
    if global > 0 {
        parts.push(format!("{global} global"));
    }
    if parts.is_empty() {
        return Vec::new();
    }
    vec![icon_row(
        "🧠",
        rgb(200, 150, 255),
        &parts.join(" · "),
        rgb(180, 180, 190),
        width,
    )]
}

/// Git summary rows: unpushed commits (+/− summed) and dirty tree (+/−),
/// plus the branch's total commit count.
fn render_git_summary_rows(data: &InfoWidgetData, width: u16, _now: i64) -> Vec<Line<'static>> {
    // Dual-repo (SSH attachment) keeps its richer standalone widget; the
    // Overview row stays a summary.
    if data.dual_git_info.is_some() {
        return Vec::new();
    }
    let Some(git) = data.git_info.as_ref() else {
        return Vec::new();
    };
    let mut lines: Vec<Line<'static>> = Vec::new();

    // Unpushed commits with summed +/− lines. `ahead` is the true count
    // from `rev-list`; the recent-log sample only holds the eight newest
    // commits, so its line totals cover every unpushed commit only while
    // `ahead` fits inside the sample.
    let unpushed: Vec<&RecentCommit> = git
        .recent_commits
        .iter()
        .filter(|commit| commit.unpushed)
        .collect();
    let unpushed_count = if git.ahead > 0 {
        git.ahead
    } else {
        unpushed.len()
    };
    if unpushed_count > 0 {
        let added: usize = unpushed
            .iter()
            .map(|commit| commit.added.unwrap_or(0))
            .sum();
        let removed: usize = unpushed
            .iter()
            .map(|commit| commit.removed.unwrap_or(0))
            .sum();
        let text = if unpushed.is_empty() {
            format!("{unpushed_count} unpushed")
        } else if unpushed_count > unpushed.len() {
            format!(
                "{unpushed_count} unpushed · recent +{} −{}",
                compact_line_count(added),
                compact_line_count(removed)
            )
        } else {
            format!(
                "{unpushed_count} unpushed · +{} −{}",
                compact_line_count(added),
                compact_line_count(removed)
            )
        };
        lines.push(icon_row(
            "⬆",
            rgb(255, 200, 100),
            &text,
            rgb(180, 180, 190),
            width,
        ));
    }

    // Dirty tree totals with +/− lines.
    if git.dirty_total > 0 {
        let text = format!(
            "{} dirty · +{} −{}",
            git.dirty_total,
            compact_line_count(git.added_total),
            compact_line_count(git.removed_total)
        );
        lines.push(icon_row(
            "🌲",
            rgb(120, 220, 160),
            &text,
            rgb(180, 180, 190),
            width,
        ));
    }

    // Total commits on the branch plus summed +/− lines across the
    // recent-commit window. The totals cover every commit only while that
    // window holds them all; otherwise they are labeled a recent sample.
    if let Some(total) = git.total_commits
        && total > 0
    {
        let added: usize = git
            .recent_commits
            .iter()
            .map(|c| c.added.unwrap_or(0))
            .sum();
        let removed: usize = git
            .recent_commits
            .iter()
            .map(|c| c.removed.unwrap_or(0))
            .sum();
        let text = if git.recent_commits.is_empty() {
            format!("{total} commits")
        } else if git.recent_commits.len() >= total {
            format!(
                "{total} commits · +{} −{}",
                compact_line_count(added),
                compact_line_count(removed)
            )
        } else {
            format!(
                "{total} commits · recent +{} −{}",
                compact_line_count(added),
                compact_line_count(removed)
            )
        };
        lines.push(icon_row(
            "Σ",
            rgb(140, 180, 255),
            &text,
            rgb(180, 180, 190),
            width,
        ));
    }

    lines
}

/// Line/commit counts compressed like token counts: 12.3k / 1.2M.
fn compact_line_count(count: usize) -> String {
    compact_token_count(count as u64)
}

/// Working swarm agent names, capped. Only active/working agents appear:
/// the full dock (idle included) stays in the dedicated swarm widget.
fn render_swarm_agent_names(data: &InfoWidgetData, width: u16) -> Vec<Line<'static>> {
    if data.swarm_agent_names.is_empty() {
        return Vec::new();
    }
    const MAX_ROWS: usize = 6;
    let shown = data.swarm_agent_names.len().min(MAX_ROWS);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(shown + 1);
    for name in &data.swarm_agent_names[..shown] {
        lines.push(icon_row(
            "🐝",
            rgb(255, 200, 100),
            name,
            rgb(180, 180, 190),
            width,
        ));
    }
    if data.swarm_agent_names.len() > shown {
        lines.push(Line::from(Span::styled(
            clip(
                &format!("+{} more", data.swarm_agent_names.len() - shown),
                width.saturating_sub(2) as usize,
            ),
            Style::default().fg(rgb(140, 140, 150)),
        )));
    }
    lines
}

/// Todo list at the panel's end: content text with status markers, capped.
/// Mirrors the todos view's status vocabulary for the glyph per item.
pub(crate) fn render_todo_list(data: &InfoWidgetData, width: u16) -> Vec<Line<'static>> {
    if data.todos_items.is_empty() {
        return Vec::new();
    }
    const MAX_ROWS: usize = 6;
    // Running/blocked first, then pending, completed last: when the list
    // overflows, the `+N more` row carries the completed items and the
    // active ones stay visible. Sorting borrowed rows avoids cloning the
    // full list every render tick.
    let mut items: Vec<&TodoRow> = data.todos_items.iter().collect();
    items.sort_by_key(|item| todo_sort_rank(item));
    let shown = items.len().min(MAX_ROWS);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(shown + 1);
    for item in &items[..shown] {
        let (glyph, color) = if item.blocked {
            ("⛔", rgb(255, 120, 120))
        } else if item.status == "completed" {
            ("☑", rgb(120, 220, 160))
        } else if item.status == "in_progress" {
            ("◐", rgb(255, 220, 140))
        } else {
            ("○", rgb(180, 180, 190))
        };
        let text = if item.blocked {
            format!("{} (blocked)", item.content)
        } else {
            item.content.clone()
        };
        lines.push(icon_row(glyph, color, &text, rgb(180, 180, 190), width));
    }
    if items.len() > shown {
        lines.push(Line::from(Span::styled(
            clip(
                &format!("+{} more", items.len() - shown),
                width.saturating_sub(2) as usize,
            ),
            Style::default().fg(rgb(140, 140, 150)),
        )));
    }
    lines
}

fn non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Rank for the Overview's todo ordering: active items first (blocked,
/// in-progress, then pending), completed last.
fn todo_sort_rank(item: &TodoRow) -> u8 {
    if item.blocked {
        0
    } else if item.status == "in_progress" {
        1
    } else if item.status == "completed" {
        3
    } else {
        2
    }
}

/// One-row TODO summary for the Overview. Counts use the same status
/// vocabulary as the todos view; blocked mirrors its rule (incomplete +
/// `blocked_by` nonempty). Format: `☑ 3/7 done (43%) · 2 doing · 1 blocked`.
fn render_todos_summary_row(data: &InfoWidgetData, width: u16) -> Vec<Line<'static>> {
    let Some(summary) = data.todos_summary.as_ref().filter(|s| s.should_render()) else {
        return Vec::new();
    };
    let mut text = format!(
        "{}/{} done ({}%)",
        summary.completed,
        summary.total,
        summary.percent()
    );
    if summary.in_progress > 0 {
        text.push_str(&format!(" · {} doing", summary.in_progress));
    }
    if summary.pending > 0 {
        text.push_str(&format!(" · {} pending", summary.pending));
    }
    if summary.blocked > 0 {
        text.push_str(&format!(" · {} blocked", summary.blocked));
    }
    vec![icon_row(
        "☑",
        rgb(120, 220, 160),
        &text,
        rgb(180, 180, 190),
        width,
    )]
}

// Tips widget - rotating helpful tips and keyboard shortcuts
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "info_widget_cloud_reflow_tests.rs"]
mod cloud_reflow_tests;

#[cfg(test)]
#[path = "info_widget_startup_tests.rs"]
mod startup_tests;

#[cfg(test)]
#[path = "info_widget_tests.rs"]
mod tests;

fn format_event_for_expanded(
    event: &MemoryEvent,
    max_width: usize,
) -> (&'static str, String, Color) {
    match &event.kind {
        MemoryEventKind::EmbeddingComplete { latency_ms, hits } => (
            "→",
            clip(&format!("{} hits ({}ms)", hits, latency_ms), max_width),
            rgb(140, 180, 255),
        ),
        MemoryEventKind::SidecarRelevant { memory_preview } => {
            ("✓", clip(memory_preview, max_width), rgb(100, 200, 100))
        }
        MemoryEventKind::MemorySurfaced { memory_preview } => {
            ("★", clip(memory_preview, max_width), rgb(255, 220, 100))
        }
        MemoryEventKind::MemoryInjected {
            count,
            prompt_chars,
            items,
            ..
        } => {
            let plural = if *count == 1 { "memory" } else { "memories" };
            let detail = items
                .first()
                .map(|item| format!(" [{}]", item.section))
                .unwrap_or_default();
            (
                "↳",
                clip(
                    &format!("{} {} ({}c){}", count, plural, prompt_chars, detail),
                    max_width,
                ),
                rgb(140, 210, 255),
            )
        }
        MemoryEventKind::MaintenanceComplete { latency_ms } => (
            "🌿",
            clip(&format!("maintained ({}ms)", latency_ms), max_width),
            rgb(120, 220, 180),
        ),
        MemoryEventKind::ExtractionStarted { reason } => (
            "🧠",
            clip(&format!("extracting: {}", reason), max_width),
            rgb(200, 150, 255),
        ),
        MemoryEventKind::ExtractionComplete { count } => (
            "✓",
            clip(&format!("saved {} memories", count), max_width),
            rgb(100, 200, 100),
        ),
        MemoryEventKind::Error { message } => ("!", clip(message, max_width), rgb(255, 100, 100)),
        MemoryEventKind::ToolRemembered {
            content, category, ..
        } => (
            "💾",
            clip(&format!("[{}] {}", category, content), max_width),
            rgb(100, 200, 100),
        ),
        MemoryEventKind::ToolRecalled { query, count } => (
            "🔍",
            clip(&format!("{} found for '{}'", count, query), max_width),
            rgb(140, 180, 255),
        ),
        MemoryEventKind::ToolForgot { id } => {
            ("🗑\u{fe0f}", clip(id, max_width), rgb(255, 170, 100))
        }
        MemoryEventKind::ToolTagged { id, tags } => (
            "🏷\u{fe0f}",
            clip(&format!("{} +{}", id, tags), max_width),
            rgb(140, 200, 255),
        ),
        MemoryEventKind::ToolLinked { from, to } => (
            "🔗",
            clip(&format!("{} → {}", from, to), max_width),
            rgb(200, 180, 255),
        ),
        MemoryEventKind::ToolListed { count } => {
            ("📋", format!("{} memories", count), rgb(140, 140, 150))
        }
        _ => ("·", String::new(), rgb(100, 100, 110)),
    }
}

#[cfg(test)]
#[path = "info_widget/tight_rect_tests.rs"]
mod tight_rect_tests;
