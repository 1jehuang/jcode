//! Turn-token cancellation, separate from transport connection lifetime.
use super::*;
use std::collections::BTreeMap;
use tokio::sync::{Notify, watch};

mod background;
pub use background::LiveBashHandoff;

/// Process-local state. Snapshots sent to clients never own a listener.
/// Each turn has one SSE writer and one inbox drain. notify_one retains a
/// permit across startup and coalesces bursts while either is busy.
#[derive(Default)]
pub(super) struct LiveProgress {
    pub(super) upgrade: std::sync::OnceLock<super::upgrade::Client>,
    pub(super) inference: std::sync::OnceLock<InferenceLog>,
    pub(super) started_at_ms: std::sync::OnceLock<u64>,
    pub(super) worker: std::sync::OnceLock<Arc<worker::Binding>>,
    data: StdMutex<LiveTurnProgress>,
    // Only outstanding calls. Match parallel completions across reporters
    // without rescanning the event history or holding the progress lock.
    tool_names: StdMutex<HashMap<String, String>>,
    // Never serialize live command controls or share them with a later leg.
    pub(super) bash_scope: std::sync::OnceLock<String>,
    bash_handoffs: StdMutex<HashMap<String, Option<background::Request>>>,
    delivery_observer: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
    pub(super) lost_receipt: std::sync::OnceLock<()>,
    pub(super) leaving: std::sync::OnceLock<()>,
    pub(super) forwarding: std::sync::atomic::AtomicBool,
    pub(super) changed: Notify,
    inbox_ready: Notify,
    // Keep IDs until the executor exits, including the gap between inbox
    // drain and publication of a user injection receipt. Never store text.
    phone_inputs: StdMutex<std::collections::HashSet<uuid::Uuid>>,
    /// The submitting relay can only resync its own named login. Never put
    /// this authorization in a serializable progress or recovery snapshot.
    pub(super) renewal_account: std::sync::OnceLock<String>,
}

impl LiveProgress {
    /// Stop and usage expiry can drop an executor while it is draining events.
    /// Neither can turn an already observed receipt loss into a known failure.
    pub(super) fn preserve_failure(&self, error: anyhow::Error) -> anyhow::Error {
        use super::continuity::Outcome;
        use jcode_provider_core::recovery::HOSTED_UNKNOWN;
        if self.lost_receipt.get().is_some() && Outcome::failure(&error) != Outcome::UnknownOutcome
        {
            return anyhow::anyhow!(
                "{HOSTED_UNKNOWN} The turn stopped after a receipt was lost. Check the conversation and workspace. Do not repeat the operation."
            );
        }
        error
    }

    pub(super) fn response_failed(&self) {
        self.snapshot().delivery_lost = true;
        if let Some(observe) = self.delivery_observer.get() {
            observe();
        }
    }

    pub(super) fn snapshot(&self) -> std::sync::MutexGuard<'_, LiveTurnProgress> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn update<T>(&self, edit: impl FnOnce(&mut LiveTurnProgress) -> T) -> T {
        let mut p = self.snapshot();
        let before = p.seq;
        let result = edit(&mut p);
        let changed = p.seq != before;
        drop(p);
        if changed {
            self.changed.notify_one();
        }
        result
    }
}

type Key = (String, String, String);
#[derive(Default)]
struct State {
    active: HashMap<Key, (watch::Sender<bool>, Arc<LiveProgress>)>,
    cancelled: HashMap<Key, Instant>,
}
#[derive(Default)]
pub(super) struct TurnCancellations(StdMutex<State>);
pub(super) struct ActiveTurn {
    registry: Arc<TurnCancellations>,
    key: Key,
    pub(super) signal: watch::Receiver<bool>,
    pub(super) progress: Arc<LiveProgress>,
}

/// Snapshot for streaming progress, reconnects and older polling clients.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LiveTurnProgress {
    /// Control metadata only. Never evidence of work or a reason to replay it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<Box<super::upgrade::Notice>>,
    /// Same non-secret vault identity as TurnResult, available after the
    /// coordinator's first accepted inference and updated on account rotation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_account: Option<String>,
    /// Model of the same accepted native inference, not the submitted route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_model: Option<String>,
    /// Full session estimate, never a delta or evidence of work on this turn.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "jcode_provider_core::deserialize_session_api_cost"
    )]
    pub session_api_cost: Option<jcode_provider_core::SessionApiCost>,
    /// In-process SSE buffering and ordering, never replayable agent activity.
    #[doc(hidden)]
    #[serde(skip)]
    pub serving_updates: super::serving::ServingUpdates,
    /// Drained once by the original mobile response writer, never a polling
    /// snapshot, progress observer or reattachment. Not a display event.
    #[doc(hidden)]
    #[serde(skip)]
    pub pending_speech: Vec<String>,
    /// The selected reverse worker's display name. Empty clears a detached
    /// worker, absent means unchanged on a delta (or an older gateway).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_machine: Option<String>,
    /// Display history independent of selection and inference activity.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "jcode_provider_core::deserialize_execution_environments"
    )]
    pub execution_environments: Option<Vec<jcode_provider_core::ExecutionEnvironment>>,
    /// An optional display hint, independent of assistant output and replay safety.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub silent_video_preview: bool,
    /// Independent display hint: a preview was omitted during this turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub video_preview_omitted: bool,
    /// Prompt tokens (including cache reads/writes) of the current model request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Output tokens of the current model request, estimated while streaming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// Assistant text streamed so far in this turn, so clients can render it
    /// live before the turn POST returns the final reply.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// Ordered display activity (text, reasoning, tool calls and results) so
    /// clients can render the remote agent loop like a local turn. `text`
    /// stays for older clients; clients that see `events` render from them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<LiveTurnEvent>,
    /// Original bytes and confirmed changes by absolute ToolDone index. Only
    /// cropped results need this side table in a full peer progress read.
    #[doc(hidden)]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub truncated_tool_receipts: BTreeMap<usize, ToolReceipt>,
    /// Replaceable display state, not replayable events. Never accumulate an
    /// entire todo card per second or mistake a worker update for model output.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub worker_live: BTreeMap<String, jcode_protocol::SwarmLiveStatus>,
    /// Bumped on every update so clients can skip unchanged snapshots.
    #[serde(default)]
    pub seq: u64,
    /// Interleaves posted by the submitting client, waiting for the agent's
    /// next safe injection point. Never serialized back to clients.
    #[serde(skip)]
    pub inbox: Vec<InterleaveRequest>,
    /// Only negotiated clients can deserialize new event variants.
    #[serde(skip)]
    pub recovery_events: bool,
    /// SSE control only. A progress/result lookup is read-only and must never
    /// authorize a credential exchange, even after a stream disconnect.
    #[serde(skip)]
    pub vault_sync_requested: bool,
    /// The original response can no longer deliver a one-use handoff receipt.
    /// This is per-leg transport state, not work or client-visible progress.
    #[serde(skip)]
    pub delivery_lost: bool,
    /// A durable worker assignment, an admitted handoff or a requested vault
    /// write can predate any model output on the current SSE connection.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub committed: bool,
}

impl LiveTurnProgress {
    pub(super) fn queue_speech(&mut self, text: &str) -> bool {
        if self.delivery_lost
            || self.pending_speech.len() >= 16
            || text.len() > 4096
            || text.chars().count() > 2000
            || text.trim().is_empty()
            || text.contains('\0')
        {
            return false;
        }
        self.pending_speech.push(text.to_owned());
        self.seq += 1;
        true
    }

    /// For full snapshots only. A legacy owner may have sent just the display
    /// prefix, which is not evidence of the original length or changes.
    pub(in crate::gateway) fn tool_receipt(
        &self,
        event_index: usize,
        name: &str,
    ) -> Option<ToolReceipt> {
        let LiveTurnEvent::ToolDone {
            output, is_error, ..
        } = self.events.get(event_index)?
        else {
            return None;
        };
        if output.ends_with(LIVE_TOOL_TRUNCATION) {
            let &(bytes, changes) = self.truncated_tool_receipts.get(&event_index)?;
            return Some((bytes, if *is_error { None } else { changes }));
        }
        Some(measure_tool_output(name, output, *is_error))
    }

    /// Copy only the unseen suffix when possible. Even a full /result fallback
    /// needs just display state, not the absolute-index receipts for /progress.
    fn result_snapshot(&self, after: Option<(usize, usize)>) -> (Self, bool) {
        let suffix = after
            .and_then(|(events, text)| Some((self.events.get(events..)?, self.text.get(text..)?)));
        let (events, text) = suffix.unwrap_or((&self.events, &self.text));
        let display = Self {
            runtime: self.runtime.clone(),
            events: events.to_vec(),
            text: text.to_owned(),
            seq: self.seq,
            served_account: self.served_account.clone(),
            served_model: self.served_model.clone(),
            session_api_cost: self.session_api_cost,
            execution_machine: self.execution_machine.clone(),
            execution_environments: self.execution_environments.clone(),
            silent_video_preview: self.silent_video_preview,
            video_preview_omitted: self.video_preview_omitted,
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            worker_live: self.worker_live.clone(),
            committed: self.committed,
            ..Default::default()
        };
        (display, suffix.is_some())
    }

    /// Capture on the executor task. Foreground calls can finish on a separate
    /// task before the executor joins them. Never retain the turn or the error.
    pub fn failure_reporter() -> Option<impl Fn(&anyhow::Error) + Send + Sync + 'static> {
        let progress = Arc::downgrade(&current_progress()?);
        Some(move |error: &anyhow::Error| {
            use super::continuity::Outcome;
            if Outcome::failure(error) == Outcome::UnknownOutcome
                && let Some(progress) = progress.upgrade()
            {
                progress.lost_receipt.get_or_init(|| ());
            }
        })
    }

    /// Register the live executor's one local delivery-loss observer. This is
    /// only a hint to recheck a related connection, never cancellation or
    /// authorization to run work. Detached viewers cannot trigger this signal.
    pub fn on_delivery_loss(observe: impl Fn() + Send + Sync + 'static) {
        let Some(progress) = current_progress() else {
            return;
        };
        // Serialize registration with a failed initial flush. Never invoke
        // external code with the progress lock held.
        let snapshot = progress.snapshot();
        if snapshot.delivery_lost {
            drop(snapshot);
            observe();
        } else {
            progress.delivery_observer.get_or_init(|| Box::new(observe));
        }
    }

    /// Status and todo snapshots may arrive before inference even starts.
    pub fn observed_work(&self) -> bool {
        self.committed
            || !self.text.is_empty()
            || self.input_tokens.is_some_and(|n| n > 0)
            || self.output_tokens.is_some_and(|n| n > 0)
            || self.events.iter().any(|event| {
                !matches!(
                    event,
                    LiveTurnEvent::Todos { .. }
                        | LiveTurnEvent::Retrying { .. }
                        | LiveTurnEvent::RetryRollback { .. }
                )
            })
    }
}

/// A message the user sent while a remote turn is running, to be injected at
/// the agent's next safe point (after the current tool, before the next model
/// call) exactly like a local soft interrupt.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InterleaveRequest {
    pub content: String,
    /// Client input can be typed or voice input, never a machine notice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_role: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

/// Most interleaves a single turn may hold before the agent drains them.
const MAX_PENDING_INTERLEAVES: usize = 32;

/// One display event of a remote turn, mirroring the agent's client events.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LiveTurnEvent {
    Retrying {
        attempt: u32,
        max: u32,
        delay_ms: u64,
    },
    RetryRollback {
        attempt: u32,
        max: u32,
    },
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    ReasoningDone {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_secs: Option<f64>,
    },
    ToolStart {
        id: String,
        name: String,
    },
    ToolInput {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        delta: String,
    },
    ToolExec {
        id: String,
    },
    ToolDone {
        id: String,
        output: String,
        #[serde(default)]
        is_error: bool,
    },
    /// Full stored card, independent of truncated model-facing tool output.
    Todos {
        payload: String,
    },
    /// A human interleave or a machine notice was injected remotely.
    Interleaved {
        content: String,
        /// New gateways send `user` for typed input. Missing means legacy.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_role: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        client_ids: Vec<String>,
    },
}

impl Eq for LiveTurnEvent {}

/// Largest tool output relayed live. The model still sees the full output.
const MAX_LIVE_TOOL_OUTPUT: usize = 64 * 1024;
const LIVE_TOOL_TRUNCATION: &str = "\n… [output truncated for live display]";

type ToolReceipt = (usize, Option<(usize, usize)>);

fn measure_tool_output(name: &str, output: &str, is_error: bool) -> ToolReceipt {
    let changes = if is_error {
        None
    } else {
        jcode_tool_types::confirmed_line_changes(name, output)
    };
    (output.len(), changes)
}

tokio::task_local! { static LIVE_PROGRESS: Arc<LiveProgress>; }

/// Outside a gateway turn the task-local is intentionally unbound.
pub(super) fn current_progress() -> Option<Arc<LiveProgress>> {
    LIVE_PROGRESS.try_with(Arc::clone).ok()
}

/// Spawned workers do not inherit task locals. They can request a sync from
/// their own coordinator, but must not keep its stream alive or write to it.
#[derive(Clone, Default)]
pub struct LiveVaultSync(std::sync::Weak<LiveProgress>);

impl LiveVaultSync {
    pub fn capture() -> Self {
        Self(LIVE_PROGRESS.try_with(Arc::downgrade).unwrap_or_default())
    }

    pub fn worker_dispatched(&self) {
        if let Some(progress) = self.0.upgrade() {
            progress.update(|p| {
                p.committed = true;
                p.seq += 1;
            });
        }
    }

    /// A local OAuth refresh may already have superseded the proxy's login.
    /// Asking for a vault write is itself a side effect. Commit to this turn
    /// before emitting the request, even if inference hasn't started yet.
    pub fn request_renewal(&self, account_key: &str) -> bool {
        let Some(progress) = self.0.upgrade() else {
            return false;
        };
        if progress.renewal_account.get().map(String::as_str) != Some(account_key) {
            return false;
        }
        progress.update(|p| {
            if p.delivery_lost || p.vault_sync_requested {
                return false;
            }
            p.committed = true;
            p.vault_sync_requested = true;
            p.seq += 1;
            true
        })
    }

    pub fn request(&self) -> bool {
        let Some(progress) = self.0.upgrade() else {
            return false;
        };
        progress.update(|p| {
            if !p.observed_work() {
                return false;
            }
            if !p.vault_sync_requested {
                p.vault_sync_requested = true;
                p.seq += 1;
            }
            true
        })
    }
}

/// Run a turn executor with live progress reporting bound to `progress`.
pub(super) async fn with_live_progress<T>(
    progress: Arc<LiveProgress>,
    f: impl std::future::Future<Output = T>,
) -> T {
    LIVE_PROGRESS.scope(progress, f).await
}

/// Publish live token counters for the turn currently executing on this task.
/// A no-op outside a gateway turn.
pub fn report_live_usage(input_tokens: Option<u64>, output_tokens: Option<u64>) {
    if let Some(report) = live_usage_reporter() {
        report(input_tokens, output_tokens);
    }
}

/// Keep the display hint on this turn's authenticated progress only. No
/// workspace path, worker identity token, or tool input belongs here.
pub fn live_execution_reporter() -> Option<impl Fn(Option<String>) + Send + Sync + 'static> {
    let progress = current_progress()?;
    Some(move |machine: Option<String>| {
        let machine = machine
            .filter(|name| {
                name.len() <= 64
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            })
            .unwrap_or_default();
        progress.update(|p| {
            if p.execution_machine.as_deref().unwrap_or("") != machine {
                p.execution_machine = Some(machine);
                p.seq += 1;
            }
        });
    })
}

/// Relay only known video notices, never arbitrary provider diagnostics.
pub fn live_video_preview_reporter() -> Option<impl Fn(bool) + Send + Sync + 'static> {
    let progress = current_progress()?;
    Some(move |omitted| {
        progress.update(|p| {
            let flag = if omitted {
                &mut p.video_preview_omitted
            } else {
                &mut p.silent_video_preview
            };
            if !*flag {
                *flag = true;
                p.seq += 1;
            }
        });
    })
}

/// Bind the coordinator's worker telemetry to this turn only. Spawned workers
/// must never write their tokens or text to the coordinator's own counters.
pub fn live_worker_reporter()
-> Option<impl Fn(BTreeMap<String, jcode_protocol::SwarmLiveStatus>) + Send + Sync + 'static> {
    let progress = current_progress()?;
    Some(move |workers| {
        progress.update(|p| {
            if p.worker_live != workers {
                p.worker_live = workers;
                p.seq += 1;
            }
        });
    })
}

/// Capture the current turn's live progress sink so streams polled on other
/// tasks can still report. `None` outside a gateway turn.
pub fn live_usage_reporter() -> Option<impl Fn(Option<u64>, Option<u64>) + Send + Sync + 'static> {
    let progress = current_progress()?;
    Some(
        move |input_tokens: Option<u64>, output_tokens: Option<u64>| {
            progress.update(|p| {
                if p.input_tokens == input_tokens && p.output_tokens == output_tokens {
                    return;
                }
                p.input_tokens = input_tokens;
                p.output_tokens = output_tokens;
                p.seq += 1;
            });
        },
    )
}
/// Capture a sink that appends streamed assistant text to the current turn's
/// live progress. `None` outside a gateway turn.
pub fn live_text_reporter() -> Option<impl Fn(&str) + Send + Sync + 'static> {
    let progress = current_progress()?;
    Some(move |delta: &str| {
        if delta.is_empty() {
            return;
        }
        progress.update(|p| {
            p.text.push_str(delta);
            p.seq += 1;
        });
    })
}
/// Capture a sink that appends display events to the current turn's live
/// progress. `None` outside a gateway turn.
pub fn live_event_reporter() -> Option<impl Fn(LiveTurnEvent) + Send + Sync + 'static> {
    let progress = current_progress()?;
    Some(move |mut event: LiveTurnEvent| {
        let names = || {
            progress
                .tool_names
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let mut receipt = None;
        match &mut event {
            LiveTurnEvent::ToolStart { id, name } => {
                names().insert(id.clone(), name.clone());
            }
            LiveTurnEvent::ToolDone {
                id,
                output,
                is_error,
            } => {
                let name = names().remove(id);
                if output.len() > MAX_LIVE_TOOL_OUTPUT {
                    receipt = Some(measure_tool_output(
                        name.as_deref().unwrap_or_default(),
                        output,
                        *is_error,
                    ));
                    output.truncate(output.floor_char_boundary(MAX_LIVE_TOOL_OUTPUT));
                    output.push_str(LIVE_TOOL_TRUNCATION);
                }
            }
            _ => {}
        }
        progress.update(|p| {
            if !p.recovery_events
                && matches!(
                    event,
                    LiveTurnEvent::Retrying { .. } | LiveTurnEvent::RetryRollback { .. }
                )
            {
                return;
            }
            if let Some(receipt) = receipt {
                p.truncated_tool_receipts.insert(p.events.len(), receipt);
            }
            p.events.push(event);
            p.seq += 1;
        });
    })
}

/// Capture a drain for interleaves posted to the current turn. `None`
/// outside a gateway turn.
pub fn live_interleave_taker() -> Option<impl Fn() -> Vec<InterleaveRequest> + Send + Sync + 'static>
{
    let progress = current_progress()?;
    Some(move || std::mem::take(&mut progress.snapshot().inbox))
}

/// Wait for an accepted message, draining every message queued so far.
/// Like the synchronous taker, this is bound only to the caller's turn.
pub fn live_interleave_receiver() -> Option<LiveInterleaves> {
    current_progress().map(LiveInterleaves)
}

pub struct LiveInterleaves(Arc<LiveProgress>);

impl LiveInterleaves {
    pub async fn recv(&mut self) -> Vec<InterleaveRequest> {
        self.deliver(|batch| batch).await
    }

    /// Keep the migration gate closed while the pump moves accepted input
    /// from the HTTP inbox into the coordinator's interrupt queue.
    pub async fn deliver<T>(&mut self, send: impl FnOnce(Vec<InterleaveRequest>) -> T) -> T {
        use std::sync::atomic::Ordering;
        loop {
            self.0.inbox_ready.notified().await;
            let mut p = self.0.snapshot();
            if !p.inbox.is_empty() {
                self.0.forwarding.store(true, Ordering::Release);
                let batch = std::mem::take(&mut p.inbox);
                drop(p);
                let result = send(batch);
                self.0.forwarding.store(false, Ordering::Release);
                return result;
            }
        }
    }
}

impl TurnCancellations {
    pub(super) fn active_progress(&self) -> Vec<Arc<LiveProgress>> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .values()
            .map(|(_, progress)| Arc::clone(progress))
            .collect()
    }

    /// Queue an interleave for an active turn. False when the turn is not
    /// running (finished or never registered) or its inbox is full.
    pub(super) fn interleave(
        &self,
        tenant: &str,
        session: &str,
        token: &str,
        request: InterleaveRequest,
    ) -> bool {
        self.enqueue(tenant, session, token, request, None)
    }

    /// If the phone checked an executor, it cannot enqueue on a replacement
    /// registered with the same ID during handoff or on a stopped executor.
    pub(super) fn enqueue(
        &self,
        tenant: &str,
        session: &str,
        token: &str,
        request: InterleaveRequest,
        checked: Option<&Arc<LiveProgress>>,
    ) -> bool {
        let state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let key = crate::isolation::turn_key(tenant, session, token);
        let Some((cancelled, progress)) = state.active.get(&key) else {
            return false;
        };
        let mut p = progress.snapshot();
        if progress.leaving.get().is_some() || p.inbox.len() >= MAX_PENDING_INTERLEAVES {
            return false;
        }
        if let Some(checked) = checked {
            if !Arc::ptr_eq(checked, progress) || *cancelled.borrow() {
                return false;
            }
            let Some(Ok(id)) = request.client_id.as_deref().map(uuid::Uuid::parse_str) else {
                return false;
            };
            let mut ids = progress
                .phone_inputs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if ids.len() >= 1024 || !ids.insert(id) {
                return false;
            }
        }
        p.inbox.push(request);
        drop(p);
        progress.inbox_ready.notify_one();
        true
    }

    /// Only for reattaching the authenticated tenant to this specific session.
    /// Legacy, untokened turns still count as busy, but cannot be reattached.
    pub(super) fn active_turn_id(&self, tenant: &str, session: &str) -> Option<String> {
        self.active_turn_clock(tenant, session)
            .map(|(token, _)| token)
    }

    pub(super) fn active_turn_clock(
        &self,
        tenant: &str,
        session: &str,
    ) -> Option<(String, Option<u64>)> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .iter()
            .find(|((owner, id, _), _)| owner == tenant && id == session)
            .map(|((_, _, token), (_, progress))| {
                let start = progress
                    .started_at_ms
                    .get()
                    .copied()
                    .filter(|_| !token.is_empty());
                (token.clone(), start)
            })
    }

    /// Only identities leave the registry, never turn/cancellation tokens.
    pub(super) fn working_sessions(&self) -> Vec<(String, String)> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .keys()
            .map(|(tenant, session, _)| (tenant.clone(), session.clone()))
            .collect()
    }

    pub(super) fn register(
        self: &Arc<Self>,
        tenant: &str,
        session: &str,
        token: &str,
    ) -> Result<ActiveTurn> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        anyhow::ensure!(
            !state
                .active
                .keys()
                .any(|(t, s, _)| t == tenant && s == session),
            "session already has an active turn"
        );
        state
            .cancelled
            .retain(|_, at| at.elapsed() < Duration::from_secs(60));
        let key = crate::isolation::turn_key(tenant, session, token);
        let cancelled = state.cancelled.contains_key(&key);
        let (sender, signal) = watch::channel(cancelled);
        let progress = Arc::new(LiveProgress::default());
        state
            .active
            .insert(key.clone(), (sender, Arc::clone(&progress)));
        Ok(ActiveTurn {
            registry: Arc::clone(self),
            key,
            signal,
            progress,
        })
    }

    /// Only retire the named predecessor. Never chase a new owner that won
    /// registration while the predecessor was unwinding.
    pub(super) async fn register_superseding(
        self: &Arc<Self>,
        tenant: &str,
        session: &str,
        token: &str,
        previous: &str,
    ) -> Result<ActiveTurn> {
        let stale = {
            let state = self.0.lock().unwrap_or_else(|error| error.into_inner());
            let key = crate::isolation::turn_key(tenant, session, previous);
            state.active.get(&key).map(|(signal, _)| {
                signal.send_replace(true);
                signal.subscribe()
            })
        };
        // Removal drops the only sender. A repeated Stop is not removal.
        if let Some(mut stale) = stale {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            while let Ok(Ok(())) = tokio::time::timeout_at(deadline, stale.changed()).await {}
        }
        self.register(tenant, session, token)
    }

    /// Only for the authenticated admin transcript. Never return the turn token.
    pub(super) fn admin_progress(&self, tenant: &str, session: &str) -> Option<LiveTurnProgress> {
        let progress = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .iter()
            .find(|((t, s, _), _)| t == tenant && s == session)
            .map(|(_, (_, p))| Arc::clone(p))?;
        let p = progress.snapshot();
        Some(LiveTurnProgress {
            runtime: p.runtime.clone(),
            served_account: None,
            served_model: None,
            session_api_cost: None,
            serving_updates: Default::default(),
            pending_speech: Vec::new(),
            execution_machine: None,
            execution_environments: None,
            silent_video_preview: p.silent_video_preview,
            video_preview_omitted: p.video_preview_omitted,
            text: p.text.clone(),
            events: p.events.clone(),
            truncated_tool_receipts: BTreeMap::new(),
            worker_live: p.worker_live.clone(),
            input_tokens: p.input_tokens,
            output_tokens: p.output_tokens,
            seq: p.seq,
            inbox: Vec::new(),
            recovery_events: p.recovery_events,
            vault_sync_requested: false,
            delivery_lost: false,
            committed: p.committed,
        })
    }

    #[cfg(test)]
    pub(super) fn progress(
        &self,
        tenant: &str,
        session: &str,
        token: &str,
    ) -> Option<LiveTurnProgress> {
        let progress = self.live_progress(tenant, session, token)?;
        Some(progress.snapshot().clone())
    }

    pub(super) fn live_progress(
        &self,
        tenant: &str,
        session: &str,
        token: &str,
    ) -> Option<Arc<LiveProgress>> {
        let state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let key = crate::isolation::turn_key(tenant, session, token);
        state
            .active
            .get(&key)
            .map(|(_, progress)| Arc::clone(progress))
    }

    pub(super) fn cancel(&self, tenant: &str, session: &str, token: &str) -> Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let key = crate::isolation::turn_key(tenant, session, token);
        if let Some((signal, _)) = state.active.get(&key) {
            signal.send_replace(true);
            return Ok(());
        }
        // Stop may win the race against the turn POST. Retain a bounded,
        // short-lived tombstone so the late POST cannot execute after Stop.
        state
            .cancelled
            .retain(|_, at| at.elapsed() < Duration::from_secs(60));
        anyhow::ensure!(
            state
                .cancelled
                .keys()
                .filter(|(owner, _, _)| owner == tenant)
                .count()
                < 256
                || state.cancelled.contains_key(&key),
            "too many cancellation requests"
        );
        state.cancelled.insert(key, Instant::now());
        Ok(())
    }
}
impl Drop for ActiveTurn {
    fn drop(&mut self) {
        self.registry
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active
            .remove(&self.key);
    }
}

/// `GET /v1/sessions/<sid>/turns/<tid>/progress`: live counters, 404 once done.
pub(super) async fn handle_progress(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    method: &str,
    session_id: &str,
    turn_id: &str,
    probe: bool,
    metrics: &Arc<StdMutex<GatewayMetrics>>,
) -> Result<()> {
    if method != "GET" {
        return respond(
            stream,
            "405 Method Not Allowed",
            "text/plain",
            b"method not allowed",
        )
        .await;
    }
    if !valid_session_id(session_id) || !valid_session_id(turn_id) {
        return respond(
            stream,
            "400 Bad Request",
            "text/plain",
            b"invalid session or turn id",
        )
        .await;
    }
    let registry = Arc::clone(
        &metrics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cancellations,
    );
    let tenant = ctx.tenant_id().as_key();
    match registry.live_progress(tenant, session_id, turn_id) {
        Some(active) => active.respond_progress(stream, probe).await,
        None => respond(stream, "404 Not Found", "text/plain", b"no active turn").await,
    }
}

impl LiveProgress {
    // Always read the same leg we verified. Even a handoff with the same UUID
    // must not inherit a previous leg's pending reads or delivery state.
    pub(super) async fn respond_progress(&self, stream: &mut TcpStream, probe: bool) -> Result<()> {
        let progress = if probe {
            // An EOF on the worker doesn't replace the SSE. Return the replay
            // fence and proof of life without history, inbox or worker cards.
            let p = self.snapshot();
            LiveTurnProgress {
                seq: p.seq,
                committed: p.observed_work(),
                ..Default::default()
            }
        } else {
            self.snapshot().clone()
        };
        let body = serde_json::to_vec(&progress)?;
        respond(stream, "200 OK", "application/json", &body).await
    }

    /// Only /result replaces the original response stream.
    pub(super) fn result_progress(
        &self,
        after: Option<(usize, usize)>,
    ) -> (LiveTurnProgress, bool) {
        let mut p = self.snapshot();
        p.delivery_lost = true;
        p.result_snapshot(after)
    }
}

/// Validate before sending any input to an executor, local or draining.
pub(super) fn interleave_input(body: &[u8]) -> Result<InterleaveRequest, &'static str> {
    let request: InterleaveRequest =
        serde_json::from_slice(body).map_err(|_| "invalid interleave")?;
    if request.content.trim().is_empty() && request.images.is_empty() {
        return Err("empty interleave");
    }
    if let Some(warning) = jcode_provider_metadata::chat_key_warning(&request.content) {
        return Err(warning);
    }
    if !matches!(
        request.display_role.as_deref(),
        None | Some("user" | "jarvis_user")
    ) {
        return Err("invalid interleave role");
    }
    Ok(request)
}

/// `POST /v1/sessions/<sid>/turns/<tid>/interleave`: inject a message into
/// the running turn at its next safe point. 409 once the turn has finished,
/// so the client falls back to sending it as the next turn.
pub(super) async fn handle_interleave(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    method: &str,
    session_id: &str,
    turn_id: &str,
    body: &[u8],
    metrics: &Arc<StdMutex<GatewayMetrics>>,
) -> Result<()> {
    if method != "POST" {
        return respond(
            stream,
            "405 Method Not Allowed",
            "text/plain",
            b"method not allowed",
        )
        .await;
    }
    if !valid_session_id(session_id) || !valid_session_id(turn_id) {
        return respond(
            stream,
            "400 Bad Request",
            "text/plain",
            b"invalid session or turn id",
        )
        .await;
    }
    let request = match interleave_input(body) {
        Ok(request) => request,
        Err(message) => {
            return respond(stream, "400 Bad Request", "text/plain", message.as_bytes()).await;
        }
    };
    let registry = Arc::clone(
        &metrics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cancellations,
    );
    if registry.interleave(ctx.tenant_id().as_key(), session_id, turn_id, request) {
        respond(
            stream,
            "202 Accepted",
            "application/json",
            br#"{"queued":true}"#,
        )
        .await
    } else {
        respond(stream, "409 Conflict", "text/plain", b"turn not running").await
    }
}

pub(super) async fn handle_cancel(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    method: &str,
    session_id: &str,
    turn_id: &str,
    forward: Option<&str>,
    metrics: &Arc<StdMutex<GatewayMetrics>>,
) -> Result<()> {
    if method != "POST" {
        return respond(
            stream,
            "405 Method Not Allowed",
            "text/plain",
            b"method not allowed",
        )
        .await;
    }
    if !valid_session_id(session_id) || !valid_session_id(turn_id) {
        return respond(
            stream,
            "400 Bad Request",
            "text/plain",
            b"invalid session or turn id",
        )
        .await;
    }
    let registry = Arc::clone(
        &metrics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cancellations,
    );
    let tenant = ctx.tenant_id().as_key();
    if let Some(current) = registry.live_progress(tenant, session_id, turn_id) {
        return cancel_live(stream, ctx, session_id, turn_id, &registry, &current).await;
    }
    // A peer request only means "signal this execution". Never turn a
    // missing local owner into another hop or an acknowledged tombstone.
    let Some(_grant) = forward else {
        return unconfirmed(stream).await;
    };
    #[cfg(target_os = "linux")]
    if continuity::uuid(turn_id) {
        let check = (ctx.clone(), session_id.to_owned(), turn_id.to_owned());
        let leased = tokio::task::spawn_blocking(move || {
            continuity::pending_elsewhere(&check.0, &check.1, &check.2)
        })
        .await;
        if matches!(leased, Ok(Ok(true))) {
            // An older generation may predate the native cancel descriptor.
            // Use the existing verified one-hop bridge when it owns the lease.
            let peers = metrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .phone_peers
                .clone();
            if let Some(stopped) = peers.cancel(ctx, session_id, turn_id, _grant).await {
                return if stopped {
                    accepted(stream).await
                } else {
                    unconfirmed(stream).await
                };
            }
        }
        if worker::owner::route_cancel(stream, ctx, session_id, turn_id).await {
            return Ok(());
        }
        // Registration can win the race while we check a shared lease.
        if let Some(current) = registry.live_progress(tenant, session_id, turn_id) {
            return cancel_live(stream, ctx, session_id, turn_id, &registry, &current).await;
        }
        if !matches!(leased, Ok(Ok(false))) {
            return unconfirmed(stream).await;
        }
    }
    // Stop may precede the initial submission. Retain the bounded local
    // tombstone only when no other active lease has been identified.
    match registry.cancel(tenant, session_id, turn_id) {
        Ok(()) => accepted(stream).await,
        Err(_) => {
            respond(
                stream,
                "429 Too Many Requests",
                "text/plain",
                b"too many cancellation requests",
            )
            .await
        }
    }
}

pub(super) async fn cancel_live(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    session: &str,
    turn: &str,
    registry: &TurnCancellations,
    expected: &Arc<LiveProgress>,
) -> Result<()> {
    let key = crate::isolation::turn_key(ctx.tenant_id().as_key(), session, turn);
    let stopped = {
        let state = registry.0.lock().unwrap_or_else(|e| e.into_inner());
        state.active.get(&key).is_some_and(|(signal, active)| {
            if !Arc::ptr_eq(expected, active) {
                return false;
            }
            signal.send_replace(true);
            true
        })
    };
    if stopped {
        accepted(stream).await
    } else {
        unconfirmed(stream).await
    }
}

async fn accepted(stream: &mut TcpStream) -> Result<()> {
    respond(
        stream,
        "202 Accepted",
        "application/json",
        br#"{"cancelled":true}"#,
    )
    .await
}

pub(super) async fn unconfirmed(stream: &mut TcpStream) -> Result<()> {
    respond(
        stream,
        "503 Service Unavailable",
        "text/plain",
        b"could not confirm cancellation",
    )
    .await
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "turn_isolation_tests.rs"]
mod turn_isolation_tests;

#[cfg(test)]
#[path = "tool_receipt_tests.rs"]
mod tool_receipt_tests;
