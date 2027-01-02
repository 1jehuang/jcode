use crate::message::ToolCall;
use crate::side_panel::SidePanelSnapshot;
use crate::todo::TodoItem;
pub use jcode_background_types::{
    BackgroundTaskCompleted, BackgroundTaskProgress, BackgroundTaskProgressEvent,
    BackgroundTaskProgressKind, BackgroundTaskProgressSource, BackgroundTaskStalled,
    BackgroundTaskStatus,
};
pub use jcode_batch_types::{BatchProgress, BatchSubcallProgress, BatchSubcallState};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ToolStatus {
    Running,
    Completed,
    Error,
}

impl ToolStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ToolStatus::Running => "running",
            ToolStatus::Completed => "completed",
            ToolStatus::Error => "error",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolEvent {
    pub session_id: String,
    pub message_id: String,
    pub tool_call_id: String,
    pub tool_name: String,
    pub status: ToolStatus,
    /// Agent-provided human-readable intent for this tool call.
    pub intent: Option<String>,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TodoEvent {
    pub session_id: String,
    pub todos: Vec<TodoItem>,
}

#[derive(Clone, Debug)]
pub struct LaneEdited {
    pub coordinator: String,
    pub worker: String,
    pub lane: String,
    pub summary: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolSummaryState {
    pub status: String,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolSummary {
    pub id: String,
    pub tool: String,
    pub state: ToolSummaryState,
}

/// Status update from a subagent (used by Task tool)
#[derive(Clone, Debug)]
pub struct SubagentStatus {
    pub session_id: String,
    pub status: String, // e.g., "calling API", "running grep", "streaming"
    pub model: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ManualToolCompleted {
    pub session_id: String,
    pub tool_call: ToolCall,
    pub output: String,
    pub is_error: bool,
    pub title: Option<String>,
    pub duration_ms: u64,
}

/// A push from a capability-declaring MCP server owned by one session.
#[derive(Clone, Debug)]
pub struct PeerMessageReceived {
    pub session_id: String,
    pub notification: String,
}

/// Type of file operation for swarm awareness
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum FileOp {
    Read,
    Write,
    Edit,
}

impl FileOp {
    pub fn as_str(&self) -> &'static str {
        match self {
            FileOp::Read => "read",
            FileOp::Write => "wrote",
            FileOp::Edit => "edited",
        }
    }

    pub fn is_modification(&self) -> bool {
        matches!(self, FileOp::Write | FileOp::Edit)
    }
}

/// File touch event for swarm coordination
#[derive(Clone, Debug)]
pub struct FileTouch {
    pub session_id: String,
    pub path: PathBuf,
    pub op: FileOp,
    /// Agent-provided intent for the tool call that touched this file.
    pub intent: Option<String>,
    /// Human-readable summary like "edited lines 45-60" or "read 200 lines"
    pub summary: Option<String>,
    /// Optional compact preview of what changed. Keep this short and already truncated.
    pub detail: Option<String>,
    /// Lines added by this touch (0 for reads).
    pub added: u64,
    /// Lines removed by this touch (0 for reads).
    pub removed: u64,
}

/// Streaming output tail for a swarm worker session, used to render the inline
/// swarm gallery's live viewports. The text is a short, already-truncated tail
/// of the worker's in-progress assistant output (not the full transcript).
#[derive(Clone, Debug)]
pub struct SwarmOutputTail {
    /// Session id of the worker producing output.
    pub session_id: String,
    /// Recent output tail (capped to a handful of lines by the producer).
    pub tail: String,
}

#[derive(Clone, Debug)]
pub struct LoginCompleted {
    pub provider: String,
    pub success: bool,
    pub message: String,
}

/// Result of the first-run onboarding default-model validation ping. Published
/// after the new-session screen runs a lightweight live check of the
/// auto-selected default model so the UI can show a single "ready"/"failed"
/// validation line instead of the usual login/import chatter.
#[derive(Clone, Debug)]
pub struct OnboardingModelValidated {
    /// Session the validation was started for; the UI ignores stale results.
    pub session_id: String,
    /// Friendly model label shown to the user (e.g. "GPT-5.5 (low)").
    pub model_label: String,
    /// Provider key backing the default model (e.g. "anthropic", "openai") so
    /// the readiness summary can avoid listing the default provider twice.
    pub provider_key: Option<String>,
    /// Whether the live validation ping succeeded.
    pub ok: bool,
    /// Optional short detail (failure reason) shown after a failed check.
    pub detail: Option<String>,
}

#[derive(Clone, Debug)]
pub struct InputShellCompleted {
    pub session_id: String,
    pub result: crate::message::InputShellResult,
}

#[derive(Clone, Debug)]
pub enum ClipboardPasteKind {
    Smart,
    ImageOnly,
    ImageUrl { fallback_text: Option<String> },
}

#[derive(Clone, Debug)]
pub enum ClipboardPasteContent {
    Text(String),
    Image {
        media_type: String,
        base64_data: String,
    },
    Empty,
    Error(String),
}

#[derive(Clone, Debug)]
pub struct ClipboardPasteCompleted {
    pub session_id: String,
    pub kind: ClipboardPasteKind,
    pub content: ClipboardPasteContent,
}

#[derive(Clone, Debug)]
pub struct ModelRefreshCompleted {
    pub session_id: String,
    pub result: std::result::Result<jcode_provider_core::ModelCatalogRefreshSummary, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiActivityKind {
    Auth,
    Catalog,
    Background,
}

impl UiActivityKind {
    pub fn scope(&self) -> &'static str {
        match self {
            Self::Auth => "auth_activity",
            Self::Catalog => "catalog_activity",
            Self::Background => "background_activity",
        }
    }
}

#[derive(Clone, Debug)]
pub struct UiActivity {
    pub session_id: Option<String>,
    pub kind: UiActivityKind,
    pub message: String,
    pub status_notice: Option<String>,
}

impl UiActivity {
    pub fn new(
        session_id: Option<String>,
        kind: UiActivityKind,
        message: impl Into<String>,
        status_notice: Option<impl Into<String>>,
    ) -> Self {
        Self {
            session_id,
            kind,
            message: message.into(),
            status_notice: status_notice.map(Into::into),
        }
    }

    pub fn auth(
        session_id: Option<String>,
        message: impl Into<String>,
        status_notice: Option<impl Into<String>>,
    ) -> Self {
        Self::new(session_id, UiActivityKind::Auth, message, status_notice)
    }

    pub fn catalog(
        session_id: Option<String>,
        message: impl Into<String>,
        status_notice: Option<impl Into<String>>,
    ) -> Self {
        Self::new(session_id, UiActivityKind::Catalog, message, status_notice)
    }

    pub fn background(
        session_id: Option<String>,
        message: impl Into<String>,
        status_notice: Option<impl Into<String>>,
    ) -> Self {
        Self::new(
            session_id,
            UiActivityKind::Background,
            message,
            status_notice,
        )
    }

    pub fn is_visible_to_session(&self, session_id: &str) -> bool {
        match self.session_id.as_deref() {
            Some(target) => target == session_id,
            None => true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct GitStatusCompleted {
    pub session_id: String,
    pub result: std::result::Result<String, String>,
}

/// A backgrounded `swarm await_members` watcher reached a terminal result
/// (members satisfied the target status, or the wait timed out).
///
/// Carries the already-rendered notification/wake payloads so the server's bus
/// monitor can deliver completion through the same notify/wake path as
/// background tasks, without re-coupling `jcode-base` to swarm internals.
#[derive(Clone, Debug)]
pub struct SwarmAwaitCompleted {
    /// Session that requested the await (delivery target).
    pub session_id: String,
    /// Whether the await completed successfully (false = timed out).
    pub completed: bool,
    /// Human-readable summary line (e.g. "All 2 members are done: fox, wolf").
    pub summary: String,
    /// Rich, already-formatted notification body (member statuses + reports).
    pub notification: String,
    /// Surface a notification card to attached clients.
    pub notify: bool,
    /// Wake an idle requesting agent (or soft-interrupt it when busy).
    pub wake: bool,
}

/// A worker report that must reach its owner's model, not just its UI.
#[derive(Clone, Debug)]
pub struct SwarmWorkerReported {
    pub session_id: String,
    pub worker_session_id: String,
    pub notification: String,
}

/// Result of a `/productivity` report generation run.
///
/// Carries already-rendered outputs (markdown + PNG bytes) so the TUI layer can
/// display/copy them without depending on the productivity crate's types here in
/// `jcode-base`.
#[derive(Clone, Debug)]
pub struct ProductivityReportReady {
    pub session_id: String,
    pub result: std::result::Result<ProductivityReportPayload, String>,
}

#[derive(Clone, Debug)]
pub struct ProductivityReportPayload {
    /// Rendered Markdown report for the transcript.
    pub markdown: String,
    /// PNG dashboard bytes.
    pub png: Vec<u8>,
    /// Filesystem path the PNG was saved to.
    pub png_path: std::path::PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SidePanelUpdated {
    pub session_id: String,
    pub snapshot: SidePanelSnapshot,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppletsUpdated {
    pub session_id: String,
    pub snapshot: jcode_applet_types::AgentApplets,
}

#[derive(Clone, Debug)]
pub enum UpdateStatus {
    Checking,
    Available {
        current: String,
        latest: String,
    },
    Downloading {
        version: String,
        /// Bytes downloaded so far (0 before the transfer starts).
        downloaded: u64,
        /// Total asset size when known, for progress-bar rendering.
        total: Option<u64>,
    },
    Installing {
        version: String,
    },
    Installed {
        version: String,
    },
    UpToDate,
    /// Automatic checks are not applicable, e.g. a local untracked checkout.
    Skipped {
        reason: String,
    },
    Error(String),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClientMaintenanceAction {
    Update,
    Rebuild,
}

impl ClientMaintenanceAction {
    pub fn noun(&self) -> &'static str {
        match self {
            Self::Update => "update",
            Self::Rebuild => "rebuild",
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Self::Update => "Update",
            Self::Rebuild => "Rebuild",
        }
    }
}

#[derive(Clone, Debug)]
pub enum SessionUpdateStatus {
    Status {
        session_id: String,
        action: ClientMaintenanceAction,
        message: String,
    },
    NoUpdate {
        session_id: String,
        current: String,
    },
    ReadyToReload {
        session_id: String,
        action: ClientMaintenanceAction,
        version: String,
    },
    Error {
        session_id: String,
        action: ClientMaintenanceAction,
        message: String,
    },
}

#[derive(Clone, Debug)]
pub enum BusEvent {
    PeerMessageReceived(PeerMessageReceived),
    ToolUpdated(ToolEvent),
    TodoUpdated(TodoEvent),
    /// A session's stored todo list, plan or goals were rewritten. Carries the
    /// session id. Unlike `TodoUpdated` this fires for every writer, and only
    /// client connections consume it, to push a fresh snapshot to windows
    /// showing that session.
    TodoStateStored(String),
    /// The coordinator changed a lane a worker owns; the worker's todo list
    /// was rewritten to match and the worker should be told.
    LaneEdited(LaneEdited),
    SubagentStatus(SubagentStatus),
    ManualToolCompleted(ManualToolCompleted),
    BatchProgress(BatchProgress),
    /// File was touched by an agent (for swarm conflict detection)
    FileTouch(FileTouch),
    /// Streaming output tail from a swarm worker, for inline gallery viewports.
    SwarmOutputTail(SwarmOutputTail),
    /// Background task completed
    BackgroundTaskCompleted(BackgroundTaskCompleted),
    /// Background task reported progress
    BackgroundTaskProgress(BackgroundTaskProgressEvent),
    /// Background task stall watchdog fired: no output/progress for its window
    BackgroundTaskStalled(BackgroundTaskStalled),
    /// A backgrounded `swarm await_members` watcher reached a terminal result.
    SwarmAwaitCompleted(SwarmAwaitCompleted),
    /// A spawned worker finished and its owner needs to coordinate next steps.
    SwarmWorkerReported(SwarmWorkerReported),
    /// Usage report fetched from providers
    UsageReport(Vec<jcode_usage_types::ProviderUsage>),
    /// Progressive usage report update while providers are still loading
    UsageReportProgress(jcode_usage_types::ProviderUsageProgress),
    /// OAuth/login flow completed in the background
    LoginCompleted(LoginCompleted),
    /// First-run onboarding finished validating the auto-selected default model.
    OnboardingModelValidated(OnboardingModelValidated),
    /// Local `!cmd` shell command completed from the input line
    InputShellCompleted(InputShellCompleted),
    /// Clipboard paste/image URL work completed off the UI thread
    ClipboardPasteCompleted(ClipboardPasteCompleted),
    /// Local model catalog refresh completed off the UI thread
    ModelRefreshCompleted(ModelRefreshCompleted),
    /// UI-visible runtime activity from auth/catalog/background operations.
    UiActivity(UiActivity),
    /// Local git status command completed off the UI thread
    GitStatusCompleted(GitStatusCompleted),
    /// Update check status from background thread
    UpdateStatus(UpdateStatus),
    /// Interactive client update status for a specific session
    SessionUpdateStatus(SessionUpdateStatus),
    /// External dictation command completed with transcript text
    DictationCompleted {
        dictation_id: String,
        session_id: Option<String>,
        text: String,
        mode: crate::protocol::TranscriptMode,
    },
    /// External dictation command failed
    DictationFailed {
        dictation_id: String,
        session_id: Option<String>,
        message: String,
    },
    /// Built-in voice input has new state (meter level, partial transcript,
    /// or a final result). The owning client polls its recording on receipt.
    VoiceInputWake,
    /// Background compaction task finished (check_and_apply should be called)
    CompactionFinished,
    /// Provider's available models list may have changed
    ModelsUpdated,
    /// A single route's usage changed. Carries its snapshot so busy agents do
    /// not prevent clients from refreshing cached picker metadata.
    ModelUsageUpdated(crate::provider::ModelRoute),
    /// Synchronous provider activation after a login/import has completed, so
    /// the model picker can stop hiding the stale pre-auth catalog.
    AuthCatalogRefreshReady,
    /// A background provider setup task selected a model for this session.
    ProviderModelActivated {
        session_id: String,
        model: String,
        provider_key: Option<String>,
        message: String,
        open_picker: bool,
    },
    /// Side panel pages were updated for a session
    SidePanelUpdated(SidePanelUpdated),
    AppletsUpdated(AppletsUpdated),
    /// Deferred Mermaid rendering completed and cached content may now be visible
    MermaidRenderCompleted,
    /// The TUI's background git-status probe produced a value that differs
    /// from the cached one, so the branch/dirty/commit chrome needs a repaint
    /// now rather than at the next unrelated redraw.
    GitInfoRefreshed,
    /// A client reload candidate binary was published (inotify). Clients
    /// re-exec onto it once idle so every session follows hot reloads.
    ClientBinaryChanged,
    /// Productivity report finished generating off the UI thread
    ProductivityReportReady(ProductivityReportReady),
}

impl BusEvent {
    /// Owner of server-consumed continuation effects. Unknown ownership stays
    /// global rather than being guessed from the publisher's current turn.
    pub fn runtime_session_id(&self) -> Option<&str> {
        match self {
            Self::PeerMessageReceived(event) => Some(&event.session_id),
            Self::FileTouch(event) => Some(&event.session_id),
            Self::LaneEdited(event) => Some(&event.worker),
            Self::BackgroundTaskCompleted(event) => Some(&event.session_id),
            Self::BackgroundTaskProgress(event) => Some(&event.session_id),
            Self::BackgroundTaskStalled(event) => Some(&event.session_id),
            Self::SwarmAwaitCompleted(event) => Some(&event.session_id),
            Self::SwarmWorkerReported(event) => Some(&event.session_id),
            Self::UiActivity(event) => event.session_id.as_deref(),
            Self::ToolUpdated(event) => Some(&event.session_id),
            Self::SubagentStatus(event) => Some(&event.session_id),
            Self::BatchProgress(event) => Some(&event.session_id),
            Self::TodoUpdated(event) => Some(&event.session_id),
            Self::SwarmOutputTail(event) => Some(&event.session_id),
            _ => None,
        }
    }
}

/// A server delivery remains pending until dispatch, including any queue write,
/// finishes. Receiving the event alone must not release the idle-upgrade fence.
#[derive(Clone)]
pub struct RuntimeBusDelivery {
    pub event: BusEvent,
    _pending: Arc<PendingRuntimeDelivery>,
    // Reserve at publication, not receipt. A detached callback queued after
    // its parent exits must still exclude transfer of its owning session.
    _activity: Option<Arc<crate::runtime_activity::ActivityReservation>>,
}

#[derive(Default)]
struct RuntimePeerBudget {
    sessions: std::collections::HashMap<String, (usize, usize)>,
    messages: usize,
    bytes: usize,
}

struct PendingRuntimeDelivery {
    count: Arc<AtomicUsize>,
    peer: Option<(Arc<Mutex<RuntimePeerBudget>>, String, usize)>,
}

impl Drop for PendingRuntimeDelivery {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
        if let Some((state, session, bytes)) = &self.peer {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.messages -= 1;
            state.bytes -= *bytes;
            if let Some(pending) = state.sessions.get_mut(session) {
                pending.0 -= 1;
                pending.1 -= *bytes;
                if pending.0 == 0 {
                    state.sessions.remove(session);
                }
            }
        }
    }
}

/// Keep the 256-event lag window without preallocating space for the largest
/// event in every slot. Clone payloads outside the channel lock and let the
/// last reader take ownership when possible. Reliable runtime delivery is
/// separate and does not use this ring.
pub struct BusReceiver(broadcast::Receiver<Arc<BusEvent>>);

impl BusReceiver {
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    pub async fn recv(&mut self) -> Result<BusEvent, broadcast::error::RecvError> {
        self.0.recv().await.map(Arc::unwrap_or_clone)
    }

    pub fn try_recv(&mut self) -> Result<BusEvent, broadcast::error::TryRecvError> {
        self.0.try_recv().map(Arc::unwrap_or_clone)
    }
}

pub struct Bus {
    sender: broadcast::Sender<Arc<BusEvent>>,
    runtime_pending: Arc<AtomicUsize>,
    runtime_peers: Arc<Mutex<RuntimePeerBudget>>,
    runtime_epoch: AtomicUsize,
    runtime_publication: Mutex<Vec<tokio::sync::mpsc::UnboundedSender<RuntimeBusDelivery>>>,
    /// Debounce state for [`Bus::publish_models_updated`]. Per-instance (not a
    /// global static) so tests can exercise coalescing on a private bus
    /// without racing other tests that publish to the global bus.
    models_updated_state: std::sync::Arc<Mutex<ModelsUpdatedPublishState>>,
}

const MODELS_UPDATED_DEBOUNCE: Duration = Duration::from_millis(750);

fn latest_update_status() -> &'static Mutex<Option<UpdateStatus>> {
    static STATE: OnceLock<Mutex<Option<UpdateStatus>>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(None))
}

#[derive(Default)]
struct ModelsUpdatedPublishState {
    last_published_at: Option<Instant>,
    publish_pending: bool,
}

#[cfg(any(test, feature = "test-support"))]
pub fn reset_models_updated_publish_state_for_tests() {
    let mut state = Bus::global()
        .models_updated_state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *state = ModelsUpdatedPublishState::default();
}

impl Bus {
    pub fn global() -> &'static Bus {
        static INSTANCE: OnceLock<Bus> = OnceLock::new();
        INSTANCE.get_or_init(Bus::new)
    }

    /// A standalone bus with its own subscribers and debounce state. Used by
    /// tests; production code shares [`Bus::global`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_isolated_for_tests() -> std::sync::Arc<Bus> {
        std::sync::Arc::new(Bus::new())
    }

    fn new() -> Bus {
        let (sender, _) = broadcast::channel(256);
        Bus {
            sender,
            runtime_pending: Arc::new(AtomicUsize::new(0)),
            runtime_peers: Arc::default(),
            runtime_epoch: AtomicUsize::new(0),
            runtime_publication: Mutex::new(Vec::new()),
            models_updated_state: std::sync::Arc::new(Mutex::new(
                ModelsUpdatedPublishState::default(),
            )),
        }
    }

    pub fn subscribe(&self) -> BusReceiver {
        BusReceiver(self.sender.subscribe())
    }

    pub fn subscribe_runtime(&self) -> tokio::sync::mpsc::UnboundedReceiver<RuntimeBusDelivery> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        self.runtime_publication
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(sender);
        receiver
    }

    /// Final synchronous exec fence. Never retain this across an await or a
    /// checkpoint, since either could publish. Events accepted before this
    /// fence must finish dispatch first; a later publisher cannot return until
    /// the replacement decision has completed.
    pub fn runtime_delivery_checkpoint(&self) -> Option<usize> {
        let _publication = self.runtime_publication.try_lock().ok()?;
        (self.runtime_pending.load(Ordering::SeqCst) == 0)
            .then(|| self.runtime_epoch.load(Ordering::SeqCst))
    }

    pub fn try_runtime_delivery_idle(&self, checkpoint: usize) -> Option<impl Drop + '_> {
        let publication = self.runtime_publication.try_lock().ok()?;
        if self.runtime_pending.load(Ordering::SeqCst) != 0
            || self.runtime_epoch.load(Ordering::SeqCst) != checkpoint
        {
            return None;
        }
        Some(publication)
    }

    pub fn publish(&self, event: BusEvent) {
        let mut publication = self
            .runtime_publication
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        publication.retain(|sender| !sender.is_closed());
        // Bound retained copies before queueing, including deliveries already being dispatched.
        let peer = if let BusEvent::PeerMessageReceived(peer) = &event
            && !publication.is_empty()
        {
            let copies = publication.len();
            let bytes = peer
                .notification
                .len()
                .saturating_add(peer.session_id.len().saturating_mul(2));
            let total_bytes = bytes.saturating_mul(copies);
            let mut budget = self
                .runtime_peers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (pending, pending_bytes) = budget
                .sessions
                .get(&peer.session_id)
                .copied()
                .unwrap_or((0, 0));
            if pending.saturating_add(copies) > 16
                || pending_bytes.saturating_add(total_bytes) > 1024 * 1024
                || budget.messages.saturating_add(copies) > 256
                || budget.bytes.saturating_add(total_bytes) > 8 * 1024 * 1024
            {
                drop(budget);
                drop(publication);
                crate::logging::event_rate_limited(
                    crate::logging::LogLevel::Warn,
                    "runtime_peer_backlog_full",
                    Duration::from_secs(60),
                    "MCP_PEER_BACKLOG_FULL",
                    vec![("policy", "reject newest peer notification")],
                );
                return;
            }
            budget.messages += copies;
            budget.bytes += total_bytes;
            let pending = budget.sessions.entry(peer.session_id.clone()).or_default();
            pending.0 += copies;
            pending.1 += total_bytes;
            Some((peer.session_id.clone(), bytes))
        } else {
            None
        };
        // Only server-consumed events need reliable delivery. Do not retain
        // ignored UI-only payloads in the runtime continuation queue.
        if matches!(
            &event,
            BusEvent::PeerMessageReceived(_)
                | BusEvent::FileTouch(_)
                | BusEvent::LaneEdited(_)
                | BusEvent::BackgroundTaskCompleted(_)
                | BusEvent::BackgroundTaskProgress(_)
                | BusEvent::BackgroundTaskStalled(_)
                | BusEvent::SwarmAwaitCompleted(_)
                | BusEvent::SwarmWorkerReported(_)
                | BusEvent::UiActivity(_)
                | BusEvent::ToolUpdated(_)
                | BusEvent::SubagentStatus(_)
                | BusEvent::BatchProgress(_)
                | BusEvent::TodoUpdated(_)
                | BusEvent::SwarmOutputTail(_)
        ) {
            publication.retain(|sender| {
                // A publication racing an existing transfer cannot block its
                // synchronous producer. Queue it without admission instead:
                // dispatch waits for the fence and rechecks durable ownership.
                let activity = match event.runtime_session_id() {
                    Some(session) => crate::runtime_activity::global().try_enter_session(session),
                    None => crate::runtime_activity::global().try_enter_global(),
                }
                .ok()
                .map(Arc::new);
                self.runtime_epoch.fetch_add(1, Ordering::SeqCst);
                self.runtime_pending.fetch_add(1, Ordering::SeqCst);
                sender
                    .send(RuntimeBusDelivery {
                        event: event.clone(),
                        _pending: Arc::new(PendingRuntimeDelivery {
                            count: self.runtime_pending.clone(),
                            peer: peer.as_ref().map(|(session, bytes)| {
                                (self.runtime_peers.clone(), session.clone(), *bytes)
                            }),
                        }),
                        _activity: activity,
                    })
                    .is_ok()
            });
        }
        if let BusEvent::UpdateStatus(status) = &event {
            let mut latest = latest_update_status()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *latest = Some(status.clone());
        }
        let _ = self.sender.send(Arc::new(event));
    }

    pub fn latest_update_status(&self) -> Option<UpdateStatus> {
        latest_update_status()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn publish_models_updated(&self) {
        // A models-updated publish means some provider catalog changed
        // out-of-band. Invalidate memoized route catalogs so the next render
        // rebuilds from the new cache instead of serving a stale memo.
        crate::provider::catalog_scheduler::bump_catalog_generation();

        let delay = {
            let now = Instant::now();
            let mut state = self
                .models_updated_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match state.last_published_at {
                None => {
                    state.last_published_at = Some(now);
                    None
                }
                Some(last) => {
                    let elapsed = now.saturating_duration_since(last);
                    if elapsed >= MODELS_UPDATED_DEBOUNCE {
                        state.last_published_at = Some(now);
                        None
                    } else if state.publish_pending {
                        return;
                    } else {
                        state.publish_pending = true;
                        Some(MODELS_UPDATED_DEBOUNCE - elapsed)
                    }
                }
            }
        };

        if let Some(delay) = delay {
            let Ok(handle) = tokio::runtime::Handle::try_current() else {
                let mut state = self
                    .models_updated_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.publish_pending = false;
                state.last_published_at = Some(Instant::now());
                drop(state);
                self.publish(BusEvent::ModelsUpdated);
                return;
            };
            // The delayed publish must flow through *this* bus instance (its
            // sender and its debounce state), not Bus::global(): an isolated
            // test bus would otherwise leak its coalesced event onto the
            // global bus and clear the wrong pending flag.
            let state = std::sync::Arc::clone(&self.models_updated_state);
            let sender = self.sender.clone();
            handle.spawn(async move {
                tokio::time::sleep(delay).await;
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.publish_pending = false;
                state.last_published_at = Some(Instant::now());
                drop(state);
                if sender.send(Arc::new(BusEvent::ModelsUpdated)).is_err() {
                    crate::logging::debug("Model update notification has no subscribers");
                }
            });
            return;
        }

        self.publish(BusEvent::ModelsUpdated);
    }
}

#[cfg(test)]
mod tests {
    use super::{Bus, BusEvent};
    use tokio::time::{Duration, timeout};

    #[tokio::test]
    async fn observer_ring_preserves_independent_payloads_and_lag_window() {
        use tokio::sync::broadcast::error::{RecvError, TryRecvError};
        let bus = Bus::new();
        let mut fast = bus.subscribe();
        let mut slow = bus.subscribe();
        bus.publish(BusEvent::TodoStateStored("original".to_owned()));
        let BusEvent::TodoStateStored(mut first) = fast.try_recv().unwrap() else {
            panic!()
        };
        first.clear();
        assert!(
            matches!(slow.recv().await, Ok(BusEvent::TodoStateStored(text)) if text == "original")
        );
        for i in 0..257 {
            bus.publish(BusEvent::TodoStateStored(i.to_string()));
            assert!(
                matches!(fast.recv().await, Ok(BusEvent::TodoStateStored(text)) if text == i.to_string())
            );
        }
        assert!(matches!(slow.try_recv(), Err(TryRecvError::Lagged(1))));
        assert!(matches!(slow.try_recv(), Ok(BusEvent::TodoStateStored(text)) if text == "1"));
        assert!(matches!(fast.try_recv(), Err(TryRecvError::Empty)));
        assert!(!fast.is_closed());
        drop(bus);
        assert!(fast.is_closed());
        assert!(matches!(fast.recv().await, Err(RecvError::Closed)));
    }

    pub(super) fn completion() -> BusEvent {
        BusEvent::SwarmAwaitCompleted(super::SwarmAwaitCompleted {
            session_id: "idle-session".into(),
            completed: true,
            summary: "finished".into(),
            notification: "accepted continuation".into(),
            notify: true,
            wake: true,
        })
    }

    #[tokio::test]
    async fn peer_messages_use_reliable_owner_scoped_runtime_delivery() {
        let bus = Bus::new_isolated_for_tests();
        let mut receiver = bus.subscribe_runtime();
        bus.publish(BusEvent::PeerMessageReceived(super::PeerMessageReceived {
            session_id: "peer-owner".into(),
            notification: "incoming peer payload".into(),
        }));
        assert!(
            bus.runtime_delivery_checkpoint().is_none(),
            "peer publication must retain runtime delivery ownership"
        );
        let delivery = timeout(Duration::from_secs(1), receiver.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivery.event.runtime_session_id(), Some("peer-owner"));
        assert!(
            matches!(&delivery.event, BusEvent::PeerMessageReceived(peer) if peer.notification == "incoming peer payload")
        );
        drop(delivery);
        assert!(bus.runtime_delivery_checkpoint().is_some());
    }

    #[tokio::test]
    async fn worker_report_uses_reliable_owner_scoped_runtime_delivery() {
        let bus = Bus::new_isolated_for_tests();
        let mut receiver = bus.subscribe_runtime();
        bus.publish(BusEvent::SwarmWorkerReported(super::SwarmWorkerReported {
            session_id: "root".into(),
            worker_session_id: "worker".into(),
            notification: "ready for next chunk".into(),
        }));
        assert!(bus.runtime_delivery_checkpoint().is_none());
        let delivery = receiver.recv().await.unwrap();
        assert_eq!(delivery.event.runtime_session_id(), Some("root"));
        assert!(
            matches!(&delivery.event, BusEvent::SwarmWorkerReported(report) if report.notification == "ready for next chunk")
        );
        drop(delivery);
        assert!(bus.runtime_delivery_checkpoint().is_some());
    }

    #[tokio::test]
    async fn runtime_delivery_fences_queued_and_delayed_continuations() {
        let bus = Bus::new_isolated_for_tests();
        let mut receiver = bus.subscribe_runtime();
        bus.publish(completion());
        assert!(
            bus.runtime_delivery_checkpoint().is_none(),
            "published but not received"
        );
        let delivery = receiver.recv().await.unwrap();
        tokio::task::yield_now().await;
        assert!(
            bus.runtime_delivery_checkpoint().is_none(),
            "received but queue delivery delayed"
        );
        let mut pending_input = Vec::new();
        if let BusEvent::SwarmAwaitCompleted(event) = &delivery.event {
            pending_input.push(event.notification.clone());
        }
        drop(delivery);
        let checkpoint = bus
            .runtime_delivery_checkpoint()
            .expect("dispatch finished");
        let snapshot = pending_input.clone();
        let fence = bus.try_runtime_delivery_idle(checkpoint).unwrap();
        assert_eq!(snapshot, ["accepted continuation"]);
        drop(fence);
    }

    #[tokio::test]
    async fn runtime_delivery_after_checkpoint_invalidates_even_if_fully_dispatched() {
        let bus = Bus::new_isolated_for_tests();
        let mut receiver = bus.subscribe_runtime();
        let old_checkpoint = bus.runtime_delivery_checkpoint().unwrap();
        bus.publish(completion());
        drop(receiver.recv().await.unwrap());
        assert!(
            bus.try_runtime_delivery_idle(old_checkpoint).is_none(),
            "the saved queue predates this delivered completion"
        );
        let fresh_checkpoint = bus.runtime_delivery_checkpoint().unwrap();
        assert!(bus.try_runtime_delivery_idle(fresh_checkpoint).is_some());
    }

    #[test]
    fn runtime_delivery_publication_is_atomic_with_final_exec_fence() {
        let bus = Bus::new_isolated_for_tests();
        let mut receiver = bus.subscribe_runtime();
        let checkpoint = bus.runtime_delivery_checkpoint().unwrap();
        let fence = bus.try_runtime_delivery_idle(checkpoint).unwrap();
        let (published, wait) = std::sync::mpsc::channel();
        let publisher = bus.clone();
        let task = std::thread::spawn(move || {
            publisher.publish(completion());
            published.send(()).unwrap();
        });
        assert!(wait.recv_timeout(Duration::from_millis(20)).is_err());
        drop(fence);
        wait.recv_timeout(Duration::from_secs(1)).unwrap();
        task.join().unwrap();
        assert!(bus.runtime_delivery_checkpoint().is_none());
        drop(receiver.try_recv().unwrap());
        assert!(bus.runtime_delivery_checkpoint().is_some());
    }

    #[tokio::test]
    async fn models_updated_publishes_are_coalesced() {
        // An isolated bus: subscribing to Bus::global() here used to race
        // other tests that publish ModelsUpdated (or any event) to the global
        // bus, making the "exactly two events" assertions flaky.
        let bus = Bus::new_isolated_for_tests();
        let mut rx = bus.subscribe();

        bus.publish_models_updated();
        bus.publish_models_updated();
        bus.publish_models_updated();

        match timeout(Duration::from_secs(1), rx.recv()).await {
            Ok(Ok(BusEvent::ModelsUpdated)) => {}
            other => panic!("expected immediate ModelsUpdated event, got {other:?}"),
        }

        match timeout(Duration::from_secs(2), rx.recv()).await {
            Ok(Ok(BusEvent::ModelsUpdated)) => {}
            other => panic!("expected coalesced delayed ModelsUpdated event, got {other:?}"),
        }

        assert!(
            timeout(Duration::from_millis(300), rx.recv())
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
#[path = "bus_peer_admission_tests.rs"]
mod peer_admission_tests;
