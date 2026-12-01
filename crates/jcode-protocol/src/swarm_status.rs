//! Purpose: Carry swarm discovery, member lifecycle and live activity snapshots.
//! Invariants: Optional telemetry remains absent for legacy producers and tool correlation IDs never serialize.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/swarm_status.rs
//! └── external: serde [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/swarm_status.rs
//! └── crates/jcode-protocol/src/lib.rs

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionActivitySnapshot {
    pub is_processing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallSummary {
    pub tool_name: String,
    pub brief_output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmChannelInfo {
    pub channel: String,
    pub member_count: usize,
}

/// Directory entry for one live swarm, used for cross-swarm discovery.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SwarmInfo {
    pub swarm_id: String,
    /// Human-readable, unique swarm label, when one has been set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_name: Option<String>,
    pub member_count: usize,
    /// Whether the requesting session belongs to this swarm.
    #[serde(default)]
    pub is_own: bool,
}

/// A shared context entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextEntry {
    pub key: String,
    pub value: String,
    pub from_session: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
}

/// Info about an agent
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentInfo {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub friendly_name: Option<String>,
    /// Files this agent has touched
    pub files_touched: Vec<String>,
    /// Current lifecycle status (ready, running, completed, failed, stopped, etc.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Optional status detail (current task, error, etc.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Stable label of the task/role this member was spawned or assigned for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_label: Option<String>,
    /// Role: "agent" or "coordinator"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Whether this member is a headless spawned session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_headless: Option<bool>,
    /// Session that owns report-back/cleanup responsibility for this member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_back_to_session_id: Option<String>,
    /// Latest structured completion report submitted by this member, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_completion_report: Option<String>,
    /// Number of currently attached live client connections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_attachments: Option<usize>,
    /// Seconds since the last status change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_age_secs: Option<u64>,
    /// Seconds since the last observed activity, independent of lifecycle transitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_age_secs: Option<u64>,
    /// Seconds running with no activity and no tool executing, when flagged by the watchdog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled_secs: Option<u64>,
    /// Live activity (whether processing + current tool name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<SessionActivitySnapshot>,
    /// Provider name (e.g. "anthropic").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    /// Provider model id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_model: Option<String>,
    /// Reasoning effort the agent's provider is running with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_effort: Option<String>,
    /// Number of turns the agent has run this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_count: Option<u64>,
    /// Tokens churned (total, including cache) within the recent lookback window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_total_tokens: Option<u64>,
    /// Output tokens produced within the recent lookback window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_output_tokens: Option<u64>,
    /// Width of the recent-token lookback window, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_window_secs: Option<u64>,
    /// Cumulative total tokens observed for the session lifetime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cumulative_total_tokens: Option<u64>,
    /// Number of completed todos for this agent's session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todos_completed: Option<usize>,
    /// Total number of todos for this agent's session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todos_total: Option<usize>,
}

/// Lightweight status snapshot for a swarm member.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStatusSnapshot {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub friendly_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_headless: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_attachments: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_age_secs: Option<u64>,
    /// Seconds since the last observed activity, independent of lifecycle transitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_age_secs: Option<u64>,
    /// Seconds stalled, when the stalled-worker watchdog flags this member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_age_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files_touched: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<SessionActivitySnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_model: Option<String>,
}

/// Swarm member status for lifecycle updates
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SwarmMemberStatus {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub friendly_name: Option<String>,
    /// Lifecycle status (ready, running, completed, failed, stopped, etc.)
    pub status: String,
    /// Optional detail (task, error, etc.)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Stable task/role label, independent of transient status details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_label: Option<String>,
    /// Role: "agent" or "coordinator"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Whether this member is a headless spawned session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_headless: Option<bool>,
    /// Number of currently attached live client connections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_attachments: Option<usize>,
    /// Seconds since the last status change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_age_secs: Option<u64>,
    /// Recent streamed output tail for live inline rendering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tail: Option<String>,
    /// Parent session used to reconstruct the spawn tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_back_to_session_id: Option<String>,
    /// Todo/plan progress as (completed, total).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo_progress: Option<(u32, u32)>,
    /// Capped detail snapshot, independent of the full status sequence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todo_items: Vec<SwarmTodoItem>,
    /// Ephemeral runtime metadata used by the live swarm card.
    #[serde(default, skip_serializing_if = "SwarmMemberRuntime::is_empty")]
    pub runtime: SwarmMemberRuntime,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SwarmMemberRuntime {
    /// Current turn's event-derived status. Never session totals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_status: Option<SwarmLiveStatus>,
    /// Foreground operation or user-authorization pause. Does not create a durable dependency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    /// Complete blocker derived from the worker's unfinished todos.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo_blocked_reason: Option<String>,
    /// Monotonic seconds spent in the current blocking operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_age_secs: Option<u64>,
    /// Full ordered todo statuses, independent of the capped detail snapshot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todo_statuses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Human-facing credential route, such as "OAuth" or "API key".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_secs: Option<u64>,
    /// Seconds since the worker's last tool event or token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_age_secs: Option<u64>,
    /// Tokens in the worker's context window as of its latest response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    /// Context window size for the worker's model, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u64>,
    /// Cumulative output tokens produced by the worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
}

impl SwarmMemberRuntime {
    pub(crate) fn is_empty(&self) -> bool {
        self.live_status.is_none()
            && self.wait_reason.is_none()
            && self.todo_blocked_reason.is_none()
            && self.wait_age_secs.is_none()
            && self.todo_statuses.is_empty()
            && self.model.is_none()
            && self.provider.is_none()
            && self.auth_method.is_none()
            && self.effort.is_none()
            && self.elapsed_secs.is_none()
            && self.activity_age_secs.is_none()
            && self.context_tokens.is_none()
            && self.context_limit.is_none()
            && self.output_tokens.is_none()
    }
}

/// Provider/tool events projected for observers. Unknown values stay absent.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SwarmLiveStatus {
    pub phase: String,
    pub elapsed_ms: u64,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    /// Tokens per second multiplied by 1000 over active streaming time.
    pub output_tps_milli: Option<u64>,
    pub connection_type: Option<String>,
    pub connection_phase: Option<String>,
    pub status_detail: Option<String>,
    pub tool_name: Option<String>,
    pub tool_intent: Option<String>,
    pub stop_reason: Option<String>,
    pub stream_message_ended: bool,
}

/// Display essentials from one todo crossing the swarm status boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SwarmTodoItem {
    pub content: String,
    /// "pending", "in_progress", or "completed".
    pub status: String,
    /// The three most recent tool calls made while this todo was active.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_intents: Vec<SwarmToolIntent>,
}

/// Display-only tool activity nested beneath an active swarm todo.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SwarmToolIntent {
    /// Internal correlation key, intentionally omitted from the wire payload.
    #[serde(default, skip_serializing)]
    pub tool_call_id: String,
    pub tool_name: String,
    pub intent: String,
    /// "running", "completed", or "error".
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<SwarmToolProgress>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SwarmToolProgress {
    pub current: u64,
    pub total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

/// Status of a member being awaited by comm_await_members
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AwaitedMemberStatus {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub friendly_name: Option<String>,
    pub status: String,
    /// Whether this member reached the target status
    pub done: bool,
    /// Latest structured completion report submitted by this member, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_report: Option<String>,
}
