use crate::bus::FileOp;
use crate::plan::VersionedPlan;
use crate::protocol::ServerEvent;
use crate::provider::Provider;
use jcode_agent_runtime::{
    InterruptSignal, SoftInterruptMessage, SoftInterruptQueue, SoftInterruptSource,
};
use jcode_swarm_core::{SwarmLifecycleStatus, SwarmMemberRecord, SwarmRole};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex as StdMutex, Weak};
use std::time::Instant;
use tokio::sync::{RwLock, mpsc};

/// Process-global registry mapping session id -> background-tool signal.
///
/// The background-tool ("move tool to background", Alt+B/Ctrl+B) signal lives on
/// the `Agent`, so a `SessionControlHandle` can normally only obtain it by
/// locking the agent mutex. When a turn is busy (e.g. running `await_members`),
/// `refresh_session_control_handle` falls back to a lock-free `cancel_only`
/// handle that historically dropped the background signal entirely, which made
/// Alt+B/Ctrl+B silently no-op (`BACKGROUND_TOOL_SIGNAL_FIRE result=no_signal_handle`).
///
/// This registry is populated every time a full `SessionControlHandle` is built
/// (which always has both the session id and the correct signal), so the
/// lock-free fallback can still fire the background signal without the agent
/// lock. Entries are keyed by session id; renames/removals reuse
/// [`rename_background_tool_signal`]/[`remove_background_tool_signal`] alongside
/// the existing shutdown-signal lifecycle.
static BACKGROUND_TOOL_SIGNALS: LazyLock<StdMutex<HashMap<String, InterruptSignal>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

// The Agent keeps its provider Arc stable across model/account/route changes.
// Key by session rather than connection so a busy reattachment cannot accidentally
// configure the connection's provisional provider. Only weak references: a
// registered control must not keep an idle session alive.
static SESSION_PROVIDERS: LazyLock<StdMutex<HashMap<String, Weak<dyn Provider>>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

pub(super) fn provider_for_session(session_id: &str) -> Option<Arc<dyn Provider>> {
    SESSION_PROVIDERS
        .lock()
        .unwrap_or_else(|poisoned| {
            crate::logging::warn("Recovering poisoned session provider registry");
            poisoned.into_inner()
        })
        .get(session_id)?
        .upgrade()
}

/// Register (or replace) the background-tool signal for a session.
pub(crate) fn register_background_tool_signal(session_id: &str, signal: InterruptSignal) {
    if let Ok(mut map) = BACKGROUND_TOOL_SIGNALS.lock() {
        map.insert(session_id.to_string(), signal);
    }
}

/// Look up the registered background-tool signal for a session, if any.
pub(crate) fn background_tool_signal_for_session(session_id: &str) -> Option<InterruptSignal> {
    BACKGROUND_TOOL_SIGNALS
        .lock()
        .ok()
        .and_then(|map| map.get(session_id).cloned())
}

/// Move a session's out-of-band control registrations to a new session id.
pub(super) fn rename_background_tool_signal(old_session_id: &str, new_session_id: &str) {
    if old_session_id == new_session_id {
        return;
    }
    if let Ok(mut map) = SESSION_PROVIDERS.lock()
        && let Some(provider) = map.remove(old_session_id)
    {
        map.insert(new_session_id.to_string(), provider);
    }
    if let Ok(mut map) = BACKGROUND_TOOL_SIGNALS.lock()
        && let Some(signal) = map.remove(old_session_id)
    {
        map.insert(new_session_id.to_string(), signal);
    }
}

/// Drop a session's out-of-band control registrations.
pub(super) fn remove_background_tool_signal(session_id: &str) {
    if let Ok(mut map) = SESSION_PROVIDERS.lock() {
        map.remove(session_id);
    }
    if let Ok(mut map) = BACKGROUND_TOOL_SIGNALS.lock() {
        map.remove(session_id);
    }
}

/// Record of a file access by an agent
#[derive(Clone, Debug)]
pub struct FileAccess {
    pub session_id: String,
    pub op: FileOp,
    pub timestamp: Instant,
    pub absolute_time: std::time::SystemTime,
    pub intent: Option<String>,
    pub summary: Option<String>,
    pub detail: Option<String>,
    /// Lines added/removed by this access (0 for reads).
    pub added: u64,
    pub removed: u64,
}

pub(super) fn latest_peer_touches(
    accesses: &[FileAccess],
    current_session_id: &str,
    swarm_session_ids: &HashSet<String>,
) -> Vec<FileAccess> {
    let mut latest_by_session: HashMap<&str, &FileAccess> = HashMap::new();

    for access in accesses.iter().filter(|access| {
        access.session_id != current_session_id
            && swarm_session_ids.contains(&access.session_id)
            && access.op.is_modification()
    }) {
        latest_by_session
            .entry(&access.session_id)
            .and_modify(|existing| {
                if access.timestamp > existing.timestamp {
                    *existing = access;
                }
            })
            .or_insert(access);
    }

    let mut latest: Vec<FileAccess> = latest_by_session.into_values().cloned().collect();
    latest.sort_by(|left, right| left.session_id.cmp(&right.session_id));
    latest
}

/// Shared ownership of the core persisted swarm coordination state.
#[derive(Clone)]
pub struct SwarmState {
    pub members: Arc<RwLock<HashMap<String, SwarmMember>>>,
    pub swarms_by_id: Arc<RwLock<HashMap<String, HashSet<String>>>>,
    pub plans: Arc<RwLock<HashMap<String, VersionedPlan>>>,
    pub coordinators: Arc<RwLock<HashMap<String, String>>>,
}

/// First-class snapshot of a single swarm's logical runtime state.
#[derive(Clone, Debug)]
pub struct SwarmRuntime {
    pub swarm_id: String,
    pub coordinator_session_id: Option<String>,
    pub member_session_ids: HashSet<String>,
    pub members: Vec<SwarmMember>,
    pub plan: Option<VersionedPlan>,
}

impl SwarmRuntime {
    pub fn has_any_state(&self) -> bool {
        self.plan.is_some() || self.coordinator_session_id.is_some() || !self.members.is_empty()
    }
}

/// Live transport attachment for a connected session.
#[derive(Clone, Debug)]
pub struct LiveSessionAttachment {
    pub connection_id: String,
    pub event_tx: mpsc::UnboundedSender<ServerEvent>,
}

impl SwarmState {
    pub fn new(
        members: HashMap<String, SwarmMember>,
        swarms_by_id: HashMap<String, HashSet<String>>,
        plans: HashMap<String, VersionedPlan>,
        coordinators: HashMap<String, String>,
    ) -> Self {
        Self {
            members: Arc::new(RwLock::new(members)),
            swarms_by_id: Arc::new(RwLock::new(swarms_by_id)),
            plans: Arc::new(RwLock::new(plans)),
            coordinators: Arc::new(RwLock::new(coordinators)),
        }
    }

    pub async fn load_runtime(&self, swarm_id: &str) -> SwarmRuntime {
        let plan = {
            let plans = self.plans.read().await;
            plans.get(swarm_id).cloned()
        };
        let coordinator_session_id = {
            let coordinators = self.coordinators.read().await;
            coordinators.get(swarm_id).cloned()
        };
        let member_session_ids = {
            let swarms = self.swarms_by_id.read().await;
            swarms.get(swarm_id).cloned().unwrap_or_default()
        };
        let mut members = {
            let members = self.members.read().await;
            members
                .values()
                .filter(|member| member.swarm_id.as_deref() == Some(swarm_id))
                .cloned()
                .collect::<Vec<_>>()
        };
        members.sort_by(|left, right| left.session_id.cmp(&right.session_id));

        SwarmRuntime {
            swarm_id: swarm_id.to_string(),
            coordinator_session_id,
            member_session_ids,
            members,
            plan,
        }
    }
}

/// Visible workers can have no session parent. Use the same ownership edge
/// as spawn authorization, not the coordinator label or the whole workspace.
pub(super) fn active_workers_for_root(
    members: &HashMap<String, SwarmMember>,
    session_id: &str,
) -> Option<usize> {
    let root = members.get(session_id)?;
    if !root.swarm_enabled || root.swarm_id.is_none() || root.report_back_to_session_id.is_some() {
        return None;
    }
    Some(
        members
            .values()
            .filter(|member| {
                member.swarm_id == root.swarm_id
                    && member.report_back_to_session_id.as_deref() == Some(session_id)
                    && matches!(member.status.as_str(), "running" | "streaming" | "thinking")
            })
            .count(),
    )
}

/// Information about a session in a swarm
#[derive(Clone, Debug)]
pub struct SwarmMember {
    pub session_id: String,
    /// Primary channel to send events to this session.
    ///
    /// This remains for backward-compatible single-sender call sites and for
    /// headless sessions that do not maintain a live attachment map.
    pub event_tx: mpsc::UnboundedSender<ServerEvent>,
    /// Live client attachments for this session keyed by connection id.
    pub event_txs: HashMap<String, mpsc::UnboundedSender<ServerEvent>>,
    /// Working directory (used to derive swarm id)
    pub working_dir: Option<PathBuf>,
    /// Swarm identifier (shared across worktrees)
    pub swarm_id: Option<String>,
    /// Whether swarm coordination is enabled for this member
    pub swarm_enabled: bool,
    /// Lifecycle status (ready, running, completed, failed, stopped, etc.)
    pub status: String,
    /// Optional detail (current task, error, etc.)
    pub detail: Option<String>,
    /// Stable, human-readable label of the task/role this member was spawned
    /// or assigned for (compacted from the spawn prompt or plan item). Unlike
    /// `detail`, this is not overwritten by transient status updates.
    pub task_label: Option<String>,
    /// Friendly name like "fox"
    pub friendly_name: Option<String>,
    /// Session that should receive direct completion report-back for this member, if any.
    pub report_back_to_session_id: Option<String>,
    /// Latest automatically captured output tail (or a legacy explicit report).
    pub latest_completion_report: Option<String>,
    /// Role: "agent" or "coordinator"
    pub role: String,
    /// When this member joined the swarm
    pub joined_at: Instant,
    /// When status was last changed
    pub last_status_change: Instant,
    /// Whether this is a headless (spawned) session vs a TUI-connected session.
    /// Headless sessions should not be automatically elected as coordinator.
    pub is_headless: bool,
    /// Recent streamed output tail (last few lines of in-progress assistant
    /// text), captured for inline swarm gallery rendering. Updated by the bus
    /// monitor from worker streaming taps; not persisted.
    pub output_tail: Option<String>,
    /// Aggregate todo progress (completed, total) for this member's session,
    /// updated from `TodoUpdated` bus events. Surfaced on the inline swarm
    /// strip; not persisted.
    pub todo_progress: Option<(u32, u32)>,
    /// Compact snapshot of this member's todo list (content + status), capped
    /// at a few entries by the bus monitor. Rendered in the focused inline
    /// swarm panel; not persisted.
    pub todo_items: Vec<crate::protocol::SwarmTodoItem>,
    /// Ephemeral model/timing metadata for the inline swarm card.
    pub runtime: crate::protocol::SwarmMemberRuntime,
}

impl SwarmMember {
    pub fn durable_record(&self) -> SwarmMemberRecord {
        SwarmMemberRecord {
            session_id: self.session_id.clone(),
            working_dir: self.working_dir.clone(),
            swarm_id: self.swarm_id.clone(),
            swarm_enabled: self.swarm_enabled,
            status: SwarmLifecycleStatus::from(self.status.clone()),
            detail: self.detail.clone(),
            task_label: self.task_label.clone(),
            friendly_name: self.friendly_name.clone(),
            report_back_to_session_id: self.report_back_to_session_id.clone(),
            latest_completion_report: self.latest_completion_report.clone(),
            role: SwarmRole::from(self.role.clone()),
            is_headless: self.is_headless,
        }
    }

    pub fn live_attachments(&self) -> Vec<LiveSessionAttachment> {
        self.event_txs
            .iter()
            .map(|(connection_id, event_tx)| LiveSessionAttachment {
                connection_id: connection_id.clone(),
                event_tx: event_tx.clone(),
            })
            .collect()
    }

    pub fn from_record(
        record: SwarmMemberRecord,
        event_tx: mpsc::UnboundedSender<ServerEvent>,
    ) -> Self {
        Self {
            session_id: record.session_id,
            event_tx,
            event_txs: HashMap::new(),
            working_dir: record.working_dir,
            swarm_id: record.swarm_id,
            swarm_enabled: record.swarm_enabled,
            status: record.status.as_str().into_owned(),
            detail: record.detail,
            task_label: record.task_label,
            friendly_name: record.friendly_name,
            report_back_to_session_id: record.report_back_to_session_id,
            latest_completion_report: record.latest_completion_report,
            role: record.role.as_str().into_owned(),
            joined_at: Instant::now(),
            last_status_change: Instant::now(),
            is_headless: record.is_headless,
            output_tail: None,
            todo_progress: None,
            todo_items: Vec::new(),
            runtime: crate::protocol::SwarmMemberRuntime::default(),
        }
    }
}

/// A shared context entry stored by the server
#[derive(Clone, Debug)]
pub struct SharedContext {
    pub key: String,
    pub value: String,
    pub from_session: String,
    pub from_name: Option<String>,
    /// When this context was created
    pub created_at: Instant,
    /// When this context was last updated
    pub updated_at: Instant,
}

/// Event types for real-time event subscription
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SwarmEventType {
    /// A file was touched (read/write/edit)
    FileTouch {
        path: String,
        op: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        intent: Option<String>,
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// A notification was broadcast
    Notification {
        notification_type: String,
        message: String,
    },
    /// A swarm plan was updated
    PlanUpdate { swarm_id: String, item_count: usize },
    /// A plan proposal was submitted
    PlanProposal {
        swarm_id: String,
        proposer_session: String,
        item_count: usize,
    },
    /// Shared context was updated
    ContextUpdate { swarm_id: String, key: String },
    /// Session status changed
    StatusChange {
        old_status: String,
        new_status: String,
    },
    /// Session joined/left swarm
    MemberChange {
        action: String, // "joined" or "left"
    },
}

/// A swarm event with metadata
#[derive(Clone, Debug)]
pub struct SwarmEvent {
    pub id: u64,
    pub session_id: String,
    pub session_name: Option<String>,
    pub swarm_id: Option<String>,
    pub event: SwarmEventType,
    pub timestamp: Instant,
    pub absolute_time: std::time::SystemTime,
}

/// Ring buffer for recent swarm events
pub(super) const MAX_EVENT_HISTORY: usize = 5000;

pub(super) type SessionInterruptQueues = Arc<RwLock<HashMap<String, SoftInterruptQueue>>>;

pub(super) async fn register_session_event_sender(
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    session_id: &str,
    connection_id: &str,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) {
    let mut members = swarm_members.write().await;
    if let Some(member) = members.get_mut(session_id) {
        member.event_tx = event_tx.clone();
        member.event_txs.insert(connection_id.to_string(), event_tx);
    }
}

pub(super) async fn unregister_session_event_sender(
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    session_id: &str,
    connection_id: &str,
) {
    let mut members = swarm_members.write().await;
    if let Some(member) = members.get_mut(session_id) {
        member.event_txs.remove(connection_id);
        if let Some((_, tx)) = member.event_txs.iter().next() {
            member.event_tx = tx.clone();
        }
    }
}

/// Send synchronously, moving the original payload into the final live queue.
/// In particular, a closed queue must not cause a large swarm snapshot clone.
pub(super) fn send_event_to_targets<'a>(
    targets: impl IntoIterator<Item = &'a mpsc::UnboundedSender<ServerEvent>>,
    event: ServerEvent,
) -> usize {
    send_event_to_targets_recover(targets, event).unwrap_or(0)
}

/// Return the original payload when every queue is closed or rejects delivery.
/// A caller can then use its fallback without cloning successful events first.
fn send_event_to_targets_recover<'a>(
    targets: impl IntoIterator<Item = &'a mpsc::UnboundedSender<ServerEvent>>,
    event: ServerEvent,
) -> Result<usize, Box<ServerEvent>> {
    let mut targets = targets.into_iter().filter(|tx| !tx.is_closed()).peekable();
    let mut delivered = 0;
    while let Some(tx) = targets.next() {
        if targets.peek().is_none() {
            return match tx.send(event) {
                Ok(()) => Ok(delivered + 1),
                Err(error) if delivered == 0 => Err(Box::new(error.0)),
                Err(_) => Ok(delivered),
            };
        }
        delivered += usize::from(tx.send(event.clone()).is_ok());
    }
    Err(Box::new(event))
}

// Keep sends outside the session lock without allocating for the usual single
// attachment. Multiple recipients retain their original iteration order.
enum RecipientSnapshot {
    Empty,
    One(mpsc::UnboundedSender<ServerEvent>),
    Many(Vec<mpsc::UnboundedSender<ServerEvent>>),
}

impl FromIterator<mpsc::UnboundedSender<ServerEvent>> for RecipientSnapshot {
    fn from_iter<T: IntoIterator<Item = mpsc::UnboundedSender<ServerEvent>>>(iter: T) -> Self {
        let mut iter = iter.into_iter();
        let Some(first) = iter.next() else {
            return Self::Empty;
        };
        let Some(second) = iter.next() else {
            return Self::One(first);
        };
        let mut targets = Vec::with_capacity(iter.size_hint().0.saturating_add(2).max(4));
        targets.push(first);
        targets.push(second);
        targets.extend(iter);
        Self::Many(targets)
    }
}

impl RecipientSnapshot {
    fn as_slice(&self) -> &[mpsc::UnboundedSender<ServerEvent>] {
        match self {
            Self::Empty => &[],
            Self::One(tx) => std::slice::from_ref(tx),
            Self::Many(targets) => targets,
        }
    }
}

#[cfg(test)]
#[path = "state_fanout_tests.rs"]
mod fanout_tests;

#[cfg(test)]
#[path = "state_turn_delivery_tests.rs"]
mod turn_delivery_tests;

pub(super) async fn fanout_session_event(
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    session_id: &str,
    event: ServerEvent,
) -> usize {
    fanout_session_event_recover(swarm_members, session_id, event)
        .await
        .unwrap_or(0)
}

async fn fanout_session_event_recover(
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    session_id: &str,
    event: ServerEvent,
) -> Result<usize, Box<ServerEvent>> {
    super::live_status::observe(session_id, &event);
    let targets = {
        let mut members = swarm_members.write().await;
        let Some(member) = members.get_mut(session_id) else {
            return Err(Box::new(event));
        };

        member.event_txs.retain(|_, tx| !tx.is_closed());
        crate::stream_batching::note_session_targets(session_id, member.event_txs.keys());

        if member.event_txs.is_empty() {
            RecipientSnapshot::One(member.event_tx.clone())
        } else {
            if let Some((_, tx)) = member.event_txs.iter().next() {
                member.event_tx = tx.clone();
            }
            member
                .event_txs
                .values()
                .cloned()
                .collect::<RecipientSnapshot>()
        }
    };

    send_event_to_targets_recover(targets.as_slice(), event)
}

pub(super) async fn fanout_live_client_event(
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    session_id: &str,
    event: ServerEvent,
) -> usize {
    let targets = {
        let mut members = swarm_members.write().await;
        let Some(member) = members.get_mut(session_id) else {
            return 0;
        };

        member.event_txs.retain(|_, tx| !tx.is_closed());
        member
            .event_txs
            .values()
            .cloned()
            .collect::<RecipientSnapshot>()
    };

    send_event_to_targets(targets.as_slice(), event)
}

/// Deliver `event` to every live attachment of `session_id` except the
/// connection that caused it.
pub(super) async fn fanout_peer_client_event(
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    session_id: &str,
    exclude_connection_id: &str,
    event: ServerEvent,
) -> usize {
    let targets = {
        let mut members = swarm_members.write().await;
        let Some(member) = members.get_mut(session_id) else {
            return 0;
        };
        member.event_txs.retain(|_, tx| !tx.is_closed());
        member
            .event_txs
            .iter()
            .filter(|(connection_id, _)| connection_id.as_str() != exclude_connection_id)
            .map(|(_, tx)| tx.clone())
            .collect::<RecipientSnapshot>()
    };
    send_event_to_targets(targets.as_slice(), event)
}

#[path = "turn_stop_log.rs"]
mod turn_stop_log;

/// Owns one turn's event queue. Closing or aborting the producer drains all
/// accepted events before releasing the runtime's publication reservation.
pub(super) struct TurnEventChannel {
    tx: mpsc::UnboundedSender<ServerEvent>,
    close: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl TurnEventChannel {
    pub(super) fn new(
        session_id: String,
        members: Arc<RwLock<HashMap<String, SwarmMember>>>,
        fallback: mpsc::UnboundedSender<ServerEvent>,
        lease: &crate::agent::TurnLease,
    ) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<ServerEvent>();
        let (close, mut closed) = tokio::sync::oneshot::channel();
        // Read the live roster only at an eligible tool boundary. A busy
        // roster defers the check rather than holding up the turn.
        lease.swarm_nudge.watch({
            let members = Arc::clone(&members);
            let session_id = session_id.clone();
            move || {
                // A busy roster is unknown, not an idle swarm. Retry at the next boundary.
                let Ok(members) = members.try_read() else {
                    return None;
                };
                active_workers_for_root(&members, &session_id)
            }
        });
        let publication = lease.publication_pin();
        let identity = lease.identity().clone();
        let task = tokio::spawn(async move {
            let _publication = publication;
            let mut stop_log = turn_stop_log::StopLog::default();
            // A hard process termination cannot emit TURN_STOP. This paired
            // marker lets investigators detect a turn with no terminal record.
            crate::logging::event_info(
                "TURN_START",
                [
                    ("session", session_id.clone()),
                    ("runtime", identity.runtime_generation.clone()),
                    ("turn", identity.turn_id.to_string()),
                ],
            );
            let started = ServerEvent::TurnStarted {
                identity: identity.clone(),
            };
            if let Err(started) = fanout_session_event_recover(&members, &session_id, started).await
            {
                let _ = fallback.send(*started);
            }
            loop {
                let event = tokio::select! {
                    biased;
                    _ = &mut closed => { rx.close(); break; }
                    event = rx.recv() => event,
                };
                let Some(event) = event else {
                    break;
                };
                stop_log.observe(&session_id, &identity, &event);
                match &event {
                    ServerEvent::ToolExec { name, .. } => {
                        crate::agents_status::tool_started(&session_id, name)
                    }
                    ServerEvent::ToolDone { .. } => crate::agents_status::tool_done(&session_id),
                    _ => {}
                }
                let event = ServerEvent::TurnEvent {
                    identity: identity.clone(),
                    event: Box::new(event),
                };
                if let Err(event) = fanout_session_event_recover(&members, &session_id, event).await
                {
                    let _ = fallback.send(*event);
                }
            }
            while let Some(event) = rx.recv().await {
                stop_log.observe(&session_id, &identity, &event);
                let event = ServerEvent::TurnEvent {
                    identity: identity.clone(),
                    event: Box::new(event),
                };
                if let Err(event) = fanout_session_event_recover(&members, &session_id, event).await
                {
                    let _ = fallback.send(*event);
                }
            }
            stop_log.finish(&session_id, &identity);
        });
        Self {
            tx,
            close: Some(close),
            task: Some(task),
        }
    }

    pub(super) fn sender(&self) -> mpsc::UnboundedSender<ServerEvent> {
        self.tx.clone()
    }

    pub(super) async fn finish(mut self) {
        self.close.take();
        if let Some(task) = self.task.take()
            && let Err(error) = task.await
        {
            crate::logging::warn(&format!("Turn event drain failed: {error}"));
        }
    }
}

impl Drop for TurnEventChannel {
    fn drop(&mut self) {
        // Dropping JoinHandle detaches the drain task. It must not be aborted:
        // already queued events still own the runtime publication reservation.
        self.close.take();
    }
}

fn enqueue_soft_interrupt(
    session_id: &str,
    queue: &SoftInterruptQueue,
    content: String,
    images: Vec<(String, String)>,
    urgent: bool,
    source: SoftInterruptSource,
    client_id: Option<String>,
) -> bool {
    if !enqueue_soft_interrupt_with_id(queue, content, images, urgent, source, client_id) {
        return false;
    }

    if matches!(
        source,
        SoftInterruptSource::User | SoftInterruptSource::JarvisUser
    ) {
        crate::wait_registry::notify_user_input(session_id);
    }
    true
}

/// Try to enqueue without consuming the message: clones only when the lock
/// is healthy, so a poisoned lock leaves the caller holding the original and
/// free to persist it to disk instead of silently dropping it.
fn enqueue_soft_interrupt_ref(
    session_id: &str,
    queue: &SoftInterruptQueue,
    content: &str,
    images: &[(String, String)],
    urgent: bool,
    source: SoftInterruptSource,
) -> bool {
    let Ok(mut pending) = queue.lock() else {
        return false;
    };
    let content_bytes = content.len();
    let content_chars = content.chars().count();
    let pending_before = pending.len();
    pending.push(SoftInterruptMessage {
        content: content.to_string(),
        images: images.to_vec(),
        urgent,
        source,
        client_id: None,
    });
    crate::logging::info(&format!(
        "SOFT_INTERRUPT_QUEUE_PUSH source={:?} urgent={} content_bytes={} content_chars={} pending_before={} pending_after={}",
        source,
        urgent,
        content_bytes,
        content_chars,
        pending_before,
        pending.len()
    ));
    drop(pending);
    if matches!(
        source,
        SoftInterruptSource::User | SoftInterruptSource::JarvisUser
    ) {
        crate::wait_registry::notify_user_input(session_id);
    }
    true
}

pub(super) fn enqueue_soft_interrupt_with_id(
    queue: &SoftInterruptQueue,
    content: String,
    images: Vec<(String, String)>,
    urgent: bool,
    source: SoftInterruptSource,
    client_id: Option<String>,
) -> bool {
    let content_bytes = content.len();
    let content_chars = content.chars().count();
    if let Ok(mut pending) = queue.lock() {
        let pending_before = pending.len();
        pending.push(SoftInterruptMessage {
            content,
            images,
            urgent,
            source,
            client_id,
        });
        crate::logging::info(&format!(
            "SOFT_INTERRUPT_QUEUE_PUSH source={:?} urgent={} content_bytes={} content_chars={} pending_before={} pending_after={}",
            source,
            urgent,
            content_bytes,
            content_chars,
            pending_before,
            pending.len()
        ));
        true
    } else {
        crate::logging::warn(&format!(
            "SOFT_INTERRUPT_QUEUE_PUSH_FAILED source={:?} urgent={} content_bytes={} content_chars={} reason=queue_lock_poisoned",
            source, urgent, content_bytes, content_chars
        ));
        false
    }
}

/// Lock-free control-plane handles for a live session.
///
/// This intentionally exposes only out-of-band controls that are safe to use
/// while a turn owns the Agent mutex. Stateful operations such as history
/// mutation, model changes, or direct tool execution should continue to
/// coordinate through the Agent lock after the turn is idle/stopped.
#[derive(Clone)]
pub struct SessionControlHandle {
    pub session_id: String,
    soft_interrupt_queue: SoftInterruptQueue,
    background_tool_signal: Option<InterruptSignal>,
    stop_current_turn_signal: InterruptSignal,
}

impl SessionControlHandle {
    /// The provider uses interior synchronization for request configuration.
    /// Never use this to mutate conversation state or an already-sent request.
    pub fn with_provider(self, provider: Arc<dyn Provider>) -> Self {
        if let Ok(mut map) = SESSION_PROVIDERS.lock() {
            map.retain(|_, provider| provider.strong_count() > 0);
            map.insert(self.session_id.clone(), Arc::downgrade(&provider));
        }
        self
    }

    pub fn provider_handle(&self) -> Option<Arc<dyn Provider>> {
        provider_for_session(&self.session_id)
    }

    pub fn new(
        session_id: impl Into<String>,
        soft_interrupt_queue: SoftInterruptQueue,
        background_tool_signal: InterruptSignal,
        stop_current_turn_signal: InterruptSignal,
    ) -> Self {
        let session_id = session_id.into();
        // Mirror the signal into the process-global registry so the lock-free
        // `cancel_only` fallback (used while the agent mutex is busy, e.g. during
        // `await_members`) can still fire it. Without this, Alt+B/Ctrl+B silently
        // no-ops for busy turns.
        register_background_tool_signal(&session_id, background_tool_signal.clone());
        Self {
            session_id,
            soft_interrupt_queue,
            background_tool_signal: Some(background_tool_signal),
            stop_current_turn_signal,
        }
    }

    pub fn cancel_only(
        session_id: impl Into<String>,
        soft_interrupt_queue: SoftInterruptQueue,
        stop_current_turn_signal: InterruptSignal,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            soft_interrupt_queue,
            background_tool_signal: None,
            stop_current_turn_signal,
        }
    }

    pub fn queue_soft_interrupt(
        &self,
        content: String,
        images: Vec<(String, String)>,
        urgent: bool,
        source: SoftInterruptSource,
    ) -> bool {
        self.queue_soft_interrupt_with_id(content, images, urgent, source, None)
    }

    pub fn queue_soft_interrupt_with_id(
        &self,
        content: String,
        images: Vec<(String, String)>,
        urgent: bool,
        source: SoftInterruptSource,
        client_id: Option<String>,
    ) -> bool {
        enqueue_soft_interrupt(
            &self.session_id,
            &self.soft_interrupt_queue,
            content,
            images,
            urgent,
            source,
            client_id,
        )
    }

    /// Soft interrupts queued and not yet injected.
    pub fn pending_soft_interrupt_count(&self) -> usize {
        self.soft_interrupt_queue
            .lock()
            .map(|queue| queue.len())
            .unwrap_or(0)
    }

    /// Remove the queued interrupts whose caller id is in `client_ids`.
    ///
    /// Injection drains the queue under the same lock, so each requested id is
    /// reported exactly once: in `cancelled` if it was still queued, otherwise
    /// in `not_queued` (already injected, or never queued here). Order follows
    /// the request, and duplicate requested ids are reported once.
    pub fn cancel_soft_interrupts_by_id(
        &self,
        client_ids: &[String],
    ) -> (Vec<String>, Vec<String>) {
        let mut requested: Vec<String> = Vec::new();
        for id in client_ids {
            if !requested.contains(id) {
                requested.push(id.clone());
            }
        }
        let removed: Vec<String> = match self.soft_interrupt_queue.lock() {
            Ok(mut queue) => {
                let mut removed = Vec::new();
                queue.retain(|message| match &message.client_id {
                    Some(id) if requested.contains(id) => {
                        removed.push(id.clone());
                        false
                    }
                    _ => true,
                });
                removed
            }
            Err(_) => {
                crate::logging::warn(&format!(
                    "SOFT_INTERRUPT_QUEUE_CANCEL_BY_ID_FAILED session={} reason=queue_lock_poisoned",
                    self.session_id
                ));
                Vec::new()
            }
        };
        let (cancelled, not_queued): (Vec<String>, Vec<String>) =
            requested.into_iter().partition(|id| removed.contains(id));
        crate::logging::info(&format!(
            "SOFT_INTERRUPT_QUEUE_CANCEL_BY_ID session={} cancelled={} not_queued={}",
            self.session_id,
            cancelled.len(),
            not_queued.len()
        ));
        (cancelled, not_queued)
    }

    pub fn clear_soft_interrupts(&self) {
        if let Ok(mut queue) = self.soft_interrupt_queue.lock() {
            let cleared = queue.len();
            queue.clear();
            crate::logging::info(&format!(
                "SOFT_INTERRUPT_QUEUE_CLEAR session={} cleared={}",
                self.session_id, cleared
            ));
        } else {
            crate::logging::warn(&format!(
                "SOFT_INTERRUPT_QUEUE_CLEAR_FAILED session={} reason=queue_lock_poisoned",
                self.session_id
            ));
        }
    }

    /// Fire the stop-current-turn signal. Returns the signal's fire epoch so
    /// callers that schedule a deferred [`reset_cancel_if_epoch`](Self::reset_cancel_if_epoch)
    /// can avoid erasing a newer cancel that fired in the meantime (issue #428).
    ///
    /// Also fires every cancel signal registered for currently running turns
    /// of this session. The handle's own signal can be a stale instance that
    /// the streaming turn never observes (reattach after reload/disconnect,
    /// server-initiated turns, headless recovery), which used to make Esc show
    /// "Interrupting..." while the model kept generating for minutes
    /// (issue #428).
    pub fn request_cancel(&self) -> u64 {
        crate::logging::info(&format!(
            "SESSION_CANCEL_SIGNAL_FIRE session={}",
            self.session_id
        ));
        crate::mobile_push::mark_cancelled(&self.session_id);
        self.stop_current_turn_signal.fire();
        let active_turn_signals =
            crate::turn_cancel_registry::active_turn_signals(&self.session_id);
        let mut fired_active = 0usize;
        for signal in &active_turn_signals {
            if signal.same_instance(&self.stop_current_turn_signal) {
                continue;
            }
            signal.fire();
            fired_active += 1;
        }
        if fired_active > 0 {
            crate::logging::info(&format!(
                "SESSION_CANCEL_ACTIVE_TURN_SIGNALS_FIRED session={} fired={} registered={}",
                self.session_id,
                fired_active,
                active_turn_signals.len()
            ));
        }
        // Signal locally before callbacks: a remote request registering during
        // Stop can observe the signal even if it missed the callback snapshot.
        // Losing the mobile connection alone does not fire either path.
        crate::turn_cancel_registry::remote::fire(&self.session_id);
        self.stop_current_turn_signal.epoch()
    }

    pub fn reset_cancel(&self) {
        crate::logging::info(&format!(
            "SESSION_CANCEL_SIGNAL_RESET session={}",
            self.session_id
        ));
        self.stop_current_turn_signal.reset();
    }

    /// Reset the cancel signal only if no newer cancel fired since `epoch`
    /// was captured from [`request_cancel`](Self::request_cancel). Timed
    /// resets (used when the running turn is not owned by this connection)
    /// must use this instead of [`reset_cancel`](Self::reset_cancel):
    /// an unconditional deferred reset can erase a newer, not-yet-observed
    /// cancel, making repeated Esc presses appear to be ignored (issue #428).
    pub fn reset_cancel_if_epoch(&self, epoch: u64) -> bool {
        let reset = self.stop_current_turn_signal.reset_if_epoch(epoch);
        crate::logging::info(&format!(
            "SESSION_CANCEL_SIGNAL_RESET session={} epoch={} applied={}",
            self.session_id, epoch, reset
        ));
        reset
    }

    pub fn request_background_current_tool(&self) -> bool {
        // Prefer the directly-held signal; fall back to the process-global
        // registry for lock-free (`cancel_only`) handles built while the agent
        // mutex was busy. This is what makes Alt+B/Ctrl+B work during a busy
        // turn such as `await_members`.
        let signal = self
            .background_tool_signal
            .clone()
            .or_else(|| background_tool_signal_for_session(&self.session_id));
        if let Some(signal) = signal {
            signal.fire();
            crate::logging::info(&format!(
                "BACKGROUND_TOOL_SIGNAL_FIRE session={} result=sent",
                self.session_id
            ));
            true
        } else {
            crate::logging::warn(&format!(
                "BACKGROUND_TOOL_SIGNAL_FIRE session={} result=no_signal_handle",
                self.session_id
            ));
            false
        }
    }

    pub fn stop_current_turn_signal(&self) -> InterruptSignal {
        self.stop_current_turn_signal.clone()
    }
}

pub(super) async fn register_session_interrupt_queue(
    queues: &SessionInterruptQueues,
    session_id: &str,
    queue: SoftInterruptQueue,
) {
    let mut guard = queues.write().await;
    guard.insert(session_id.to_string(), queue);
}

pub(super) async fn rename_session_interrupt_queue(
    queues: &SessionInterruptQueues,
    old_session_id: &str,
    new_session_id: &str,
) {
    let mut guard = queues.write().await;
    if let Some(queue) = guard.remove(old_session_id) {
        guard.insert(new_session_id.to_string(), queue);
    }
}

pub(super) async fn remove_session_interrupt_queue(
    queues: &SessionInterruptQueues,
    session_id: &str,
) {
    let mut guard = queues.write().await;
    guard.remove(session_id);
}

pub(super) async fn queue_soft_interrupt_for_session(
    session_id: &str,
    content: String,
    urgent: bool,
    source: SoftInterruptSource,
    queues: &SessionInterruptQueues,
    sessions: &super::SessionAgents,
) -> bool {
    matches!(
        queue_soft_interrupt_with_images_for_session(
            session_id,
            content,
            Vec::new(),
            urgent,
            source,
            queues,
            sessions,
        )
        .await,
        QueueOutcome::Delivered | QueueOutcome::PersistedOnly
    )
}

/// Rewrite a still-queued file-activity notice in place. Returns `false` once the
/// notice has been delivered (or was never queued live), so the caller queues
/// a fresh one instead.
pub(super) async fn replace_pending_soft_interrupt(
    session_id: &str,
    previous: &str,
    content: String,
    queues: &SessionInterruptQueues,
) -> bool {
    let Some(queue) = queues.read().await.get(session_id).cloned() else {
        return false;
    };
    let Ok(mut pending) = queue.lock() else {
        return false;
    };
    match pending.iter_mut().find(|message| {
        message.source == SoftInterruptSource::FileActivity && message.content == previous
    }) {
        Some(message) => {
            message.content = content;
            true
        }
        None => false,
    }
}

pub(super) async fn queue_soft_interrupt_with_images_for_session(
    session_id: &str,
    content: String,
    images: Vec<(String, String)>,
    urgent: bool,
    source: SoftInterruptSource,
    queues: &SessionInterruptQueues,
    sessions: &super::SessionAgents,
) -> QueueOutcome {
    if let Some(queue) = queues.read().await.get(session_id).cloned() {
        if enqueue_soft_interrupt_ref(session_id, &queue, &content, &images, urgent, source) {
            return QueueOutcome::Delivered;
        }
    } else {
        let queue = {
            let guard = sessions.read().await;
            guard.get(session_id).and_then(|agent| {
                agent
                    .try_lock()
                    .ok()
                    .map(|agent_guard| agent_guard.soft_interrupt_queue())
            })
        };

        if let Some(queue) = queue {
            register_session_interrupt_queue(queues, session_id, queue.clone()).await;
            if enqueue_soft_interrupt_ref(session_id, &queue, &content, &images, urgent, source) {
                return QueueOutcome::Delivered;
            }
        }
    }

    let session_exists = {
        let guard = sessions.read().await;
        guard.contains_key(session_id)
    } || crate::session::session_exists(session_id);

    if !session_exists {
        return QueueOutcome::NotFound;
    }

    // No live queue took the message (none registered, agent busy, or a
    // poisoned queue lock): persist it so reconnect or headless resume finds it.
    match crate::soft_interrupt_store::append(
        session_id,
        SoftInterruptMessage {
            content,
            images,
            urgent,
            source,
            client_id: None,
        },
    ) {
        Ok(()) => QueueOutcome::PersistedOnly,
        Err(err) => {
            crate::logging::warn(&format!(
                "Failed to persist deferred soft interrupt for session {}: {}",
                session_id, err
            ));
            QueueOutcome::NotFound
        }
    }
}

/// Whether a queued soft interrupt reached a live consumer or was only saved
/// to disk for a session with no available live queue.
pub(super) enum QueueOutcome {
    /// The interrupt landed in a live queue (registered or agent-held).
    Delivered,
    /// The interrupt was persisted to disk for a session with no live agent,
    /// e.g. while the owning client is disconnected.
    PersistedOnly,
    /// The session is unknown: nothing was queued or persisted.
    NotFound,
}
