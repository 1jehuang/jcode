//! Gateway-local swarm transport. Only an authenticated turn mints an endpoint.
//! Caller-supplied ids can select members of that endpoint, never a tenant or room.
use super::*;
use crate::protocol::{AgentInfo, AwaitedMemberStatus, Request, ServerEvent};
use crate::tool::{CommunicateTool, Tool, ToolContext, ToolOutput};
use anyhow::{Context, bail, ensure};
use jcode_agent_runtime::{SoftInterruptMessage, SoftInterruptQueue, SoftInterruptSource};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, Weak};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

tokio::task_local! {pub(crate) static HOSTED: Arc<Endpoint>;}

#[derive(Default)]
pub(super) struct Hub {
    rooms: Mutex<HashMap<String, Weak<Room>>>,
    limits: Mutex<HashMap<TenantId, Weak<Semaphore>>>,
}

#[derive(Serialize, Deserialize, Default)]
struct Snapshot {
    members: BTreeMap<String, AgentInfo>,
    notices: Vec<String>,
    #[serde(default)]
    waits: BTreeMap<String, Wait>,
}
#[path = "swarm_waits.rs"]
mod waits;
use waits::Wait;

struct WorkerActivity {
    call_id: String,
    tool: String,
    intent: String,
}

#[derive(Default)]
struct State {
    moving: bool,
    saved: Snapshot,
    active: HashMap<String, CancellationToken>,
    // Room-scoped display data, independent of the coordinator's connection.
    live: HashMap<String, Arc<crate::server::CaptureStatus>>,
    // Transient, never journal tool inputs or results.
    activity: HashMap<String, WorkerActivity>,
    queues: HashMap<String, Weak<Mutex<Vec<SoftInterruptMessage>>>>,
}
impl State {
    fn attached(&self, id: &str, queue: &SoftInterruptQueue) -> bool {
        self.queues
            .get(id)
            .is_some_and(|current| current.ptr_eq(&Arc::downgrade(queue)))
    }

    fn member_info(&self, member: &AgentInfo) -> AgentInfo {
        let mut info = member.clone();
        if self.active.contains_key(&member.session_id) {
            info.activity = Some(crate::protocol::SessionActivitySnapshot {
                is_processing: true,
                current_tool_name: self
                    .activity
                    .get(&member.session_id)
                    .map(|a| a.tool.clone()),
            });
        }
        info
    }
}
struct Room {
    root: String,
    store: jcode_serverless::TenantStore,
    path: PathBuf,
    _lease: std::fs::File,
    state: Mutex<State>,
    limit: Arc<Semaphore>,
    spawn_lock: Arc<tokio::sync::Mutex<()>>,
    rescan: tokio::sync::watch::Sender<()>,
}

impl Hub {
    pub(super) fn can_move(&self, scoped: &str) -> bool {
        let rooms = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
        let Some(room) = rooms.get(scoped).and_then(Weak::upgrade) else {
            return false;
        };
        let state = room.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active.is_empty() && state.saved.waits.is_empty()
    }

    /// A worker could become dispatchable during an async workspace check.
    /// Serialize the commitment with dispatch, worker completion, and input.
    /// The old scheduler must never assign a lane after a successful yield.
    pub(super) fn at_checkpoint(
        &self,
        scoped: &str,
        queue: &SoftInterruptQueue,
        commit: impl FnOnce() -> bool,
    ) -> bool {
        use jcode_serverless::gateway::{handoff::deferred, upgrade::Stage};
        let room = self
            .rooms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(scoped)
            .and_then(Weak::upgrade);
        let Some(room) = room else {
            return deferred(Stage::WaitingForTasks);
        };
        let Ok(_spawn) = room.spawn_lock.try_lock() else {
            return deferred(Stage::WaitingForTasks);
        };
        let Ok(mut state) = room.state.lock() else {
            return false;
        };
        if state.moving
            || !state.attached(scoped, queue)
            || !state.active.is_empty()
            || !state.saved.waits.is_empty()
        {
            return deferred(Stage::WaitingForTasks);
        }
        let Ok(pending) = queue.try_lock() else {
            return deferred(Stage::WaitingForInput);
        };
        if !pending.is_empty() {
            return deferred(Stage::WaitingForInput);
        }
        state.moving = commit();
        state.moving
    }

    fn room(&self, ctx: &TenantContext, session: &str) -> Result<Arc<Room>> {
        ensure!(
            !session.is_empty()
                && session
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "invalid swarm scope"
        );
        let root = ctx.execution_scope(session);
        ensure!(
            !root.starts_with("gateway-swarm:::"),
            "reserved swarm namespace"
        );
        let mut rooms = self
            .rooms
            .lock()
            .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
        if let Some(room) = rooms.get(&root).and_then(Weak::upgrade) {
            return Ok(room);
        }
        rooms.retain(|_, v| v.strong_count() > 0);
        let path = PathBuf::from(format!("swarms/{session}.json"));
        // During rolling deployments an old generation may still own workers.
        // Never mark them interrupted or overwrite their journal while it is live.
        let lease = ctx.store().scoped_lock_file(path.with_extension("lock"))?;
        lease
            .try_lock()
            .context("swarm still running on another gateway generation")?;
        let mut saved: Snapshot = match ctx.store().read_optional(&path)? {
            Some(bytes) => serde_json::from_slice(&bytes)?,
            None => Snapshot::default(),
        };
        // Never replay a side-effecting turn on restart.
        let mut recovered = !saved.waits.is_empty();
        for member in saved.members.values_mut() {
            if member.status.as_deref() == Some("running") {
                recovered = true;
                member.status = Some("failed".into());
                member.latest_completion_report =
                    Some("gateway interrupted; check work before retrying".into());
                saved.notices.push(format!(
                    "{} interrupted by gateway restart",
                    member.session_id
                ));
            }
        }
        let wait_notices = saved.resolve_waits(true);
        saved.notices.extend(wait_notices);
        if recovered {
            ctx.store()
                .replace_scoped(&path, &serde_json::to_vec(&saved)?)?;
        }
        let mut limits = self
            .limits
            .lock()
            .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
        limits.retain(|_, v| v.strong_count() > 0);
        let limit = limits
            .get(ctx.tenant_id())
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| Arc::new(Semaphore::new(8)));
        limits.insert(ctx.tenant_id().clone(), Arc::downgrade(&limit));
        let room = Arc::new(Room {
            root: root.clone(),
            store: ctx.store().clone(),
            path,
            _lease: lease,
            state: Mutex::new(State {
                saved,
                ..Default::default()
            }),
            limit,
            spawn_lock: Default::default(),
            rescan: tokio::sync::watch::channel(()).0,
        });
        rooms.insert(root, Arc::downgrade(&room));
        Ok(room)
    }
    pub(super) fn admission(self: &Arc<Self>) -> jcode_serverless::gateway::TurnAdmission {
        let hub = self.clone();
        Arc::new(move |ctx, session| {
            let hub = hub.clone();
            Box::pin(
                async move { Ok(hub.acquire_room(&ctx, &session).await? as Arc<dyn Send + Sync>) },
            )
        })
    }

    // Keep the admitted turn (and its cancellation signal) alive while workers
    // on the previous gateway finish. Never sleep holding the hub mutex, and
    // never leave a blocking lock acquisition behind on cancellation.
    async fn acquire_room(&self, ctx: &TenantContext, session: &str) -> Result<Arc<Room>> {
        let mut delay = Duration::from_millis(50);
        loop {
            match self.room(ctx, session) {
                Err(e)
                    if matches!(
                        e.downcast_ref::<std::fs::TryLockError>(),
                        Some(std::fs::TryLockError::WouldBlock)
                    ) =>
                {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(1));
                }
                result => return result,
            }
        }
    }

    pub(super) async fn attach(
        &self,
        ctx: &TenantContext,
        session: &str,
        registry: &Registry,
        provider: &Arc<dyn Provider>,
        queue: SoftInterruptQueue,
    ) -> Result<Arc<Endpoint>> {
        // Live turns already hold this room via admission. Recovery and tests
        // without an admission guard must still respect the journal lock.
        let room = self.room(ctx, session)?;
        let endpoint = Endpoint::coordinator(room, ctx.clone(), provider.clone(), queue)?
            .install(registry)
            .await;
        if registry.turn_allows("swarm") && registry.turn_allows("todo") {
            endpoint.schedule_lanes();
        }
        Ok(endpoint)
    }
}

// The shared TUI recognizes single-token senders in completion wakes and DMs.
fn worker_name(member: &AgentInfo) -> String {
    let name: String = member
        .task_label
        .as_deref()
        .unwrap_or("worker")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    if name.is_empty() {
        "worker".into()
    } else {
        name
    }
}

pub(super) fn deliver(queue: &SoftInterruptQueue, content: String) {
    queue
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(SoftInterruptMessage {
            content,
            images: vec![],
            urgent: false,
            source: SoftInterruptSource::BackgroundTask,
            client_id: None,
        });
}
impl Room {
    fn save(&self, state: &State) -> Result<()> {
        self.store
            .replace_scoped(&self.path, &serde_json::to_vec(&state.saved)?)
    }
    fn attach(&self, id: &str, queue: SoftInterruptQueue) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
        if id == self.root {
            if let Some(previous) = state.queues.get(id).and_then(Weak::upgrade) {
                if Arc::ptr_eq(&previous, &queue) {
                    return Ok(());
                }
                self.detach(&mut state, &previous)?;
            }
            state.moving = false;
            for notice in &state.saved.notices {
                deliver(&queue, notice.clone())
            }
        }
        state.queues.insert(id.into(), Arc::downgrade(&queue));
        Ok(())
    }
    // Enqueueing is not delivery: cancellation or the last safe point can
    // leave a report in a queue the next turn will never see. Journal notices
    // until detach and retain exactly the unconsumed ones in queue order.
    fn detach(&self, state: &mut State, queue: &SoftInterruptQueue) -> Result<()> {
        if !state.attached(&self.root, queue) {
            return Ok(()); // An older turn must not detach its replacement.
        }
        state.queues.remove(&self.root);
        // No listener covers the gap between turns. A tool can finish while
        // offline, so its previous intent is no longer reliable on reconnect.
        state.activity.clear();
        let mut delivered = std::mem::take(&mut state.saved.notices);
        if delivered.is_empty() {
            return Ok(());
        }
        // Never journal user interleaves or unrelated background messages.
        // Matching consumes one entry so identical reports survive separately.
        queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|msg| {
                if msg.source == SoftInterruptSource::BackgroundTask
                    && msg.client_id.is_none()
                    && let Some(i) = delivered.iter().position(|text| *text == msg.content)
                {
                    state.saved.notices.push(delivered.swap_remove(i));
                    false
                } else {
                    true
                }
            });
        if !delivered.is_empty() {
            self.save(state)?;
        }
        Ok(())
    }
    fn notify(&self, state: &mut State, notice: String) {
        if state.saved.notices.len() >= 64 {
            state.saved.notices.remove(0);
        }
        if let Some(q) = state.queues.get(&self.root).and_then(Weak::upgrade) {
            deliver(&q, notice.clone())
        }
        state.saved.notices.push(notice);
    }
    fn finish(&self, worker: &str, status: &str, report: String) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
        let Some(cancel) = state.active.remove(worker) else {
            return Ok(());
        };
        let status = if cancel.is_cancelled() {
            "stopped"
        } else {
            status
        };
        state.queues.remove(worker);
        state.activity.remove(worker);
        state.live.remove(worker);
        let member = state
            .saved
            .members
            .get_mut(worker)
            .context("unknown worker")?;
        member.status = Some(status.into());
        member.latest_completion_report = Some(report.chars().take(8192).collect());
        let sender = worker_name(member);
        let outcome = match status {
            "completed" => "completed their work.",
            "stopped" => "stopped.",
            _ => "finished with status failed.",
        };
        let report = if report.trim().is_empty() {
            "No report captured."
        } else {
            &report
        };
        self.notify(
            &mut state,
            format!(
                "Agent {sender} {outcome}\n\nFinal response:\n{}",
                report.chars().take(2048).collect::<String>()
            ),
        );
        self.resolve_waits(&mut state);
        self.changed();
        self.save(&state)
    }

    fn changed(&self) {
        crate::bus::Bus::global().publish(crate::bus::BusEvent::TodoStateStored(self.root.clone()));
        self.rescan.send_replace(());
    }
}

struct Coordinator {
    todo_events: Arc<todo_events::Listeners>,
    ctx: TenantContext,
    provider: Arc<dyn Provider>,
    tool_scope: Option<Arc<jcode_serverless::gateway::ToolScope>>,
    vault_sync: jcode_serverless::gateway::LiveVaultSync,
    // Keep the queue alive until detach, even if the agent was cancelled.
    queue: SoftInterruptQueue,
}

pub(crate) struct Endpoint {
    caller: String,
    room: Arc<Room>,
    // Child endpoints do not possess a launch capability.
    launch: Option<Coordinator>,
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        if let Some(coordinator) = &self.launch {
            let mut state = self.room.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = self.room.detach(&mut state, &coordinator.queue) {
                crate::logging::warn(&format!("gateway swarm notice persistence failed: {e}"));
            }
        }
    }
}
// Registry clones may outlive an agent. Only live turns and workers should
// pin the journal lease across a gateway upgrade.
struct HostedTool(Weak<Endpoint>, CommunicateTool, &'static [&'static str]);
const SPAWN_INHERITANCE: &str = "Hosted workers inherit the current model and attached workspace. Omit model and working_dir when spawning.";

#[async_trait::async_trait]
impl Tool for HostedTool {
    fn name(&self) -> &str {
        "swarm"
    }
    fn description(&self) -> &str {
        "Gateway swarm. Root can spawn named todo lanes in the attached workspace, stop workers and await_members. All members can list, check status and send direct messages. Completion reports reach the running parent or its next turn."
    }
    fn parameters_schema(&self) -> Value {
        let mut schema = self.1.parameters_schema();
        let properties = &mut schema["properties"];
        if let Some(fields) = properties.as_object_mut() {
            fields.remove("working_dir");
            fields.remove("model");
        }
        properties["action"]["enum"] = serde_json::json!(self.2);
        if self.2.contains(&"await_members") {
            properties["session_ids"]["description"] = "await_members: omit to follow the whole room, including workers joining during the wait.".into();
            properties["target_status"]["items"]["enum"] =
                serde_json::json!(["running", "completed", "stopped", "failed"]);
            properties["target_status"]["description"] =
                "await_members: defaults to completed/stopped/failed.".into();
            properties["timeout_minutes"]["maximum"] = 60.into();
            properties["timeout_minutes"]["description"] =
                "await_members: 1-60 minutes. Hosted wait IDs track notices only.".into();
            for field in ["notify", "wake"] {
                properties[field]["description"] = "await_members: set both notify and wake false to suppress wait notices. Never starts an idle turn.".into();
            }
        } else if let Some(properties) = properties.as_object_mut() {
            for key in [
                "session_ids",
                "mode",
                "target_status",
                "timeout_minutes",
                "notify",
                "wake",
            ] {
                properties.remove(key);
            }
        }
        schema
    }
    async fn execute(&self, mut input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let endpoint = self.0.upgrade().context("swarm turn ended")?;
        ensure!(ctx.session_id == endpoint.caller, "swarm session mismatch");
        let action = input["action"].as_str().context("swarm action required")?;
        ensure!(self.2.contains(&action), "unsupported hosted swarm action");
        if action != "spawn" {
            if action == "await_members"
                && let Some(minutes) = input["timeout_minutes"].as_u64()
            {
                input["timeout_minutes"] = minutes.min(60).into();
            }
            return HOSTED.scope(endpoint, self.1.execute(input, ctx)).await;
        }
        // Old schemas and scripts can still send overrides. Reject them
        // before CommunicateTool writes a lane, even provisionally.
        ensure!(
            input["model"].is_null() && input["working_dir"].is_null(),
            SPAWN_INHERITANCE
        );
        // CommunicateTool seeds the requested lane before asking the gateway
        // to launch. A rejected launch must not leave a phantom lane or append
        // duplicate tasks to an existing one when the caller retries.
        let _guard = endpoint.room.spawn_lock.lock().await;
        endpoint.check(&ctx.session_id, true)?;
        let before = crate::todo::load_todos(&endpoint.caller)?;
        let result = HOSTED
            .scope(endpoint.clone(), self.1.execute(input, ctx))
            .await;
        if result.is_err() && crate::todo::load_todos(&endpoint.caller)? != before {
            crate::todo::save_todos(&endpoint.caller, &before)?;
        }
        result
    }
}
// Serialize read/modify/write and lane mirroring with both kinds of spawn.
// Otherwise simultaneous worker saves can each overwrite the other's lane.
struct HostedTodo(Weak<Endpoint>, Arc<dyn Tool>);
#[async_trait::async_trait]
impl Tool for HostedTodo {
    fn name(&self) -> &str {
        self.1.name()
    }
    fn description(&self) -> &str {
        self.1.description()
    }
    fn parameters_schema(&self) -> Value {
        let mut schema = self.1.parameters_schema();
        // Gateway room wait IDs are not process-backed or daemon-local tasks.
        let fields = &mut schema["properties"]["add"]["items"]["properties"];
        let coordinator = self.0.upgrade().is_some_and(|e| e.launch.is_some());
        fields["waiting_on"]["description"] = if coordinator {
            "Resume on this session's background task IDs for up to 1h. No swarm IDs. null clears."
        } else {
            "This session's background task IDs only. No swarm IDs or auto-resume. null clears."
        }
        .into();
        schema
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let endpoint = self.0.upgrade().context("todo turn ended")?;
        let _guard = endpoint.room.spawn_lock.lock().await;
        endpoint.check(&ctx.session_id, false)?;
        let result = endpoint
            .with_todo_events(self.1.execute(input, ctx))
            .await?;
        endpoint.room.rescan.send_replace(());
        Ok(result)
    }
}

impl Endpoint {
    pub(super) async fn with_todo_events<F: std::future::Future>(&self, work: F) -> F::Output {
        match &self.launch {
            Some(root) => {
                todo_events::CURRENT
                    .scope(root.todo_events.clone(), work)
                    .await
            }
            None => work.await,
        }
    }

    fn coordinator(
        room: Arc<Room>,
        ctx: TenantContext,
        provider: Arc<dyn Provider>,
        queue: SoftInterruptQueue,
    ) -> Result<Self> {
        room.attach(&room.root, queue.clone())?;
        Ok(Self {
            caller: room.root.clone(),
            room,
            launch: Some(Coordinator {
                todo_events: Arc::default(),
                ctx,
                provider,
                tool_scope: None,
                vault_sync: jcode_serverless::gateway::LiveVaultSync::capture(),
                queue,
            }),
        })
    }

    fn current_coordinator(&self, state: &State) -> bool {
        !state.moving
            && self
                .launch
                .as_ref()
                .is_some_and(|coordinator| state.attached(&self.room.root, &coordinator.queue))
    }

    pub(super) fn active_workers_for_root(&self) -> Option<usize> {
        let state = match self.room.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => return None,
            Err(std::sync::TryLockError::Poisoned(_)) => {
                crate::logging::debug("Skipping worker count: swarm lock poisoned");
                return None;
            }
        };
        self.current_coordinator(&state)
            .then_some(state.active.len())
    }

    // The bus is process-wide. Only show events from active members of this
    // authenticated room. Late results must not clear a newer tool's intent.
    pub(super) fn tool_activity(&self, event: &crate::bus::ToolEvent) -> bool {
        let mut state = self.room.state.lock().unwrap_or_else(|e| e.into_inner());
        if !self.current_coordinator(&state) || !state.active.contains_key(&event.session_id) {
            return false;
        }
        if matches!(event.status, crate::bus::ToolStatus::Running) {
            let intent = event
                .intent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&event.tool_name)
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect();
            state.activity.insert(
                event.session_id.clone(),
                WorkerActivity {
                    call_id: event.tool_call_id.clone(),
                    tool: event.tool_name.clone(),
                    intent,
                },
            );
            true
        } else if state
            .activity
            .get(&event.session_id)
            .is_some_and(|a| a.call_id == event.tool_call_id)
        {
            state.activity.remove(&event.session_id);
            true
        } else {
            false
        }
    }

    pub(super) fn clear_activity(&self) {
        let mut state = self.room.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.current_coordinator(&state) {
            state.activity.clear();
        }
    }

    pub(super) fn statuses(&self) -> BTreeMap<String, String> {
        let state = self.room.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .saved
            .members
            .iter()
            .filter_map(|(id, m)| {
                let mut status = m.status.clone()?;
                if status == "running"
                    && let Some(activity) = state.activity.get(id)
                {
                    status = format!("running:{}", activity.intent);
                }
                Some((id.clone(), status))
            })
            .collect()
    }

    pub(super) fn live_statuses(&self) -> BTreeMap<String, crate::protocol::SwarmLiveStatus> {
        let state = self.room.state.lock().unwrap_or_else(|e| e.into_inner());
        if !self.current_coordinator(&state) {
            return BTreeMap::new();
        }
        state
            .live
            .iter()
            .map(|(id, status)| {
                let mut live = status.snapshot();
                if let Some(activity) = state.activity.get(id) {
                    live.phase = "running_tool".into();
                    live.tool_name = Some(activity.tool.clone());
                    if activity.intent != activity.tool {
                        live.tool_intent = Some(activity.intent.clone());
                    }
                }
                (id.clone(), live)
            })
            .collect()
    }

    // Only an attached coordinator may dispatch. Never keep the gateway lease
    // or provider alive while idle. Re-read on attach, worker saves and exits.
    fn schedule_lanes(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let spawn_lock = self.room.spawn_lock.clone();
        let mut rescan = self.room.rescan.subscribe();
        tokio::spawn(async move {
            loop {
                let queued = {
                    // Waiting behind a worker save must not keep an ended
                    // coordinator alive long enough to dispatch another lane.
                    let _guard = spawn_lock.lock().await;
                    let Some(endpoint) = weak.upgrade() else {
                        break;
                    };
                    if endpoint.check(&endpoint.caller, true).is_err() {
                        break;
                    }
                    endpoint.dispatch_ready()
                };
                tokio::select! {
                    result = rescan.changed() => if result.is_err() { break },
                    // Another room can free a tenant slot, without notifying us.
                    _ = tokio::time::sleep(Duration::from_secs(2)), if queued => (),
                }
            }
        });
    }

    fn dispatch_ready(&self) -> bool {
        let Ok(todos) = crate::todo::load_todos(&self.room.root) else {
            return false;
        };
        let mut retry = false;
        for lane in crate::server::lane_dispatch::dispatchable_lanes(&todos) {
            if self.room.limit.available_permits() == 0 {
                return true;
            }
            let label = todos
                .iter()
                .find(|t| crate::todo::stages::lane_id(t) == lane)
                .and_then(crate::todo::stages::lane_group)
                .unwrap_or_else(|| lane.clone());
            if let Err(e) = self.spawn(label, lane.clone(), "") {
                crate::logging::warn(&format!("gateway lane {lane} dispatch failed: {e}"));
                retry = true;
            }
        }
        retry
    }

    fn actions(&self) -> &'static [&'static str] {
        if self.launch.is_some() {
            &[
                "spawn",
                "stop",
                "list",
                "message",
                "status",
                "await_members",
            ]
        } else {
            &["list", "message", "status"]
        }
    }
    async fn install(mut self, registry: &Registry) -> Arc<Self> {
        if let Some(root) = &mut self.launch {
            root.tool_scope = registry.turn_scope();
        }
        let endpoint = Arc::new(self);
        if let Some(todo) = registry.unregister("todo").await {
            registry
                .register(
                    "todo".into(),
                    Arc::new(HostedTodo(Arc::downgrade(&endpoint), todo)),
                )
                .await;
        }
        registry
            .register(
                "swarm".into(),
                Arc::new(HostedTool(
                    Arc::downgrade(&endpoint),
                    CommunicateTool::new(),
                    endpoint.actions(),
                )),
            )
            .await;
        endpoint
    }
    fn check(&self, caller: &str, root: bool) -> Result<()> {
        let state = self
            .room
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
        ensure!(
            self.caller == caller
                && ((caller == self.room.root && self.current_coordinator(&state))
                    || (!root
                        && state
                            .active
                            .get(caller)
                            .is_some_and(|token| !token.is_cancelled()))),
            "unauthorized swarm request"
        );
        Ok(())
    }
    pub(crate) async fn dispatch(&self, request: Request) -> Result<ServerEvent> {
        let id = request.id();
        let room = &self.room;
        match request {
            Request::CommSpawn {
                session_id,
                label,
                lane_id,
                initial_message,
                model,
                working_dir,
                ..
            } => {
                self.check(&session_id, true)?;
                ensure!(model.is_none() && working_dir.is_none(), SPAWN_INHERITANCE);
                let new_session_id = self.spawn(
                    label.context("label required")?,
                    lane_id.context("lane required")?,
                    initial_message.as_deref().unwrap_or(""),
                )?;
                Ok(ServerEvent::CommSpawnResponse {
                    id,
                    session_id,
                    new_session_id,
                })
            }
            Request::CommList { session_id, .. } => {
                self.check(&session_id, false)?;
                let mut members = vec![AgentInfo {
                    session_id: room.root.clone(),
                    role: Some("coordinator".into()),
                    ..Default::default()
                }];
                let state = room
                    .state
                    .lock()
                    .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
                members.extend(state.saved.members.values().map(|m| state.member_info(m)));
                Ok(ServerEvent::CommMembers { id, members })
            }
            Request::CommStatus {
                session_id,
                target_session,
                ..
            } => {
                self.check(&session_id, false)?;
                let state = room
                    .state
                    .lock()
                    .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
                let m = state
                    .saved
                    .members
                    .get(&target_session)
                    .context("unknown worker")?;
                let mut snapshot: crate::protocol::AgentStatusSnapshot =
                    serde_json::from_value(serde_json::to_value(state.member_info(m))?)?;
                snapshot.detail = m
                    .latest_completion_report
                    .clone()
                    .or_else(|| m.detail.clone());
                Ok(ServerEvent::CommStatusResponse { id, snapshot })
            }
            Request::CommStop {
                session_id,
                target_session,
                ..
            } => {
                self.check(&session_id, true)?;
                let state = room
                    .state
                    .lock()
                    .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
                state
                    .active
                    .get(&target_session)
                    .context("unknown active worker")?
                    .cancel();
                Ok(ServerEvent::Done { id })
            }
            Request::CommMessage {
                from_session,
                to_session,
                message,
                to_swarm,
                channel,
                ..
            } => {
                self.check(&from_session, false)?;
                ensure!(
                    to_swarm.is_none() && channel.is_none() && message.len() <= 16384,
                    "only bounded direct messages supported"
                );
                let target = to_session.context("to_session required")?;
                let mut state = room
                    .state
                    .lock()
                    .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
                let sender = if from_session == room.root {
                    "coordinator".to_owned()
                } else {
                    worker_name(
                        state
                            .saved
                            .members
                            .get(&from_session)
                            .context("unknown sender")?,
                    )
                };
                let text = format!("DM from {sender}: {message}");
                if target == room.root {
                    room.notify(&mut state, text);
                    room.save(&state)?;
                } else {
                    deliver(
                        &state
                            .queues
                            .get(&target)
                            .and_then(Weak::upgrade)
                            .context("worker not connected")?,
                        text,
                    );
                }
                Ok(ServerEvent::Done { id })
            }
            Request::CommAwaitMembers {
                session_id,
                session_ids,
                target_status,
                mode,
                timeout_secs,
                notify,
                wake,
                ..
            } => {
                self.check(&session_id, true)?;
                let wait = Wait::new(
                    session_ids,
                    target_status,
                    mode.as_deref() == Some("any"),
                    wake || notify,
                );
                room.await_members(id, wait, timeout_secs)
            }
            _ => bail!("unsupported hosted swarm request"),
        }
    }
    fn spawn(&self, label: String, lane: String, prompt: &str) -> Result<String> {
        let coordinator = self
            .launch
            .as_ref()
            .context("only a coordinator can spawn")?;
        let room = self.room.clone();
        // Limit simultaneous work, not the lifetime of a session. Terminal
        // members remain in the journal for status, reports and waits.
        let permit = room
            .limit
            .clone()
            .try_acquire_owned()
            .context("tenant worker limit reached")?;
        let child = format!("gateway-swarm:::{}", uuid::Uuid::new_v4());
        let binding = remote_exec::bind_swarm_child(&room.root, &child)?;
        let token = CancellationToken::new();
        let mut state = room
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
        ensure!(self.current_coordinator(&state), "swarm turn ended");
        ensure!(
            !state
                .active
                .keys()
                .any(|key| state.saved.members[key].detail.as_ref() == Some(&lane)),
            "lane already active"
        );
        // The coordinator may finish before the spawned task first runs.
        // Stage its fixed child grant before making the assignment durable.
        let worker_grant = coordinator.ctx.stage_worker_grant()?;
        let mut todos = crate::todo::load_todos(&room.root)?;
        // A manual retry can name an existing lane after it finished. Linking
        // alone would return its historical tasks even if none are open.
        ensure!(
            crate::server::swarm_todo_link::apply_assignment(&mut todos, &lane, "", &child),
            "worker lane has no open tasks"
        );
        let tasks = crate::todo::link_worker_lane(&room.root, &child, &lane)?;
        ensure!(!tasks.is_empty(), "empty worker lane");
        let input = format!(
            "You are worker {child} in lane {label}. Coordinator: {}. Only work on this lane. Return a completion report.\nTasks: {}\n{prompt}",
            room.root,
            serde_json::to_string(&tasks)?
        );
        state.saved.members.insert(
            child.clone(),
            AgentInfo {
                session_id: child.clone(),
                status: Some("running".into()),
                detail: Some(lane),
                task_label: Some(label),
                role: Some("agent".into()),
                is_headless: Some(true),
                report_back_to_session_id: Some(room.root.clone()),
                ..Default::default()
            },
        );
        if let Err(e) = room.save(&state) {
            state.saved.members.remove(&child);
            return Err(e);
        }
        if let Err(e) = crate::todo::save_todos(&room.root, &todos) {
            state.saved.members.remove(&child);
            room.save(&state)?;
            return Err(e);
        }
        // A saved lane may launch before the coordinator's first inference.
        // Failure now cannot safely authorize replay of the original prompt.
        coordinator.vault_sync.worker_dispatched();
        state.active.insert(child.clone(), token.clone());
        let live = Arc::new(crate::server::CaptureStatus::new());
        state.live.insert(child.clone(), live.clone());
        // An implicit room-wide wait may be watching for a new running
        // worker. Only resolve after the assignment is committed. A notice
        // write failure must not turn a committed launch into a retry.
        if room.resolve_waits(&mut state)
            && let Err(e) = room.save(&state)
        {
            crate::logging::warn(&format!("swarm wait persistence failed: {e}"));
        }
        drop(state);
        let provider = coordinator.provider.clone();
        // Worker setup can run after the parent agent and its policy are gone.
        let scope = coordinator.tool_scope.clone();
        let id = child.clone();
        tokio::spawn(async move {
            use futures::FutureExt;
            let (_binding, _permit) = (binding, permit);
            let work = async {
                // Setup must be inside catch_unwind too. The assignment is
                // already durable, so a panic must finish this worker, not
                // strand it as active or cause the scheduler to replay it.
                let provider = provider.fork();
                let registry = tool_scope::registry(provider.clone(), scope).await;
                let _endpoint = Endpoint {
                    room: room.clone(),
                    caller: id.clone(),
                    launch: None,
                }
                .install(&registry)
                .await;
                let mut session = Session::create_with_id(id.clone(), None, None);
                let mobile = remote_exec::sandbox::managed(&room.root);
                if mobile {
                    session.system_prompt = Some(super::sandbox::system_prompt(true));
                }
                session.use_external_store();
                // This is a fresh worker, not a saved model selection. The fork
                // already owns the route and rotation policy. Let Agent read
                // its model instead of re-selecting it from a bare display ID.
                session.reasoning_effort = provider.reasoning_effort();
                // Do not grant ambient gateway tools or access to host history.
                let allowed = [
                    "read",
                    "agentgrep",
                    "edit",
                    "write",
                    "apply_patch",
                    "bash",
                    "swarm",
                    "todo",
                    "env",
                    "bg",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect();
                let mut agent = Agent::new_with_session(provider, registry, session, Some(allowed));
                if mobile {
                    agent.set_memory_enabled(false);
                }
                crate::tool::restrict_swarm_child(&room.root, &id)?;
                room.attach(&id, agent.soft_interrupt_queue())?;
                agent
                    .run_once_capture_observed(&input, None, Some(&live))
                    .await
            };
            // The grant enforces its deadline from staging, not from this
            // task's first poll. A delayed task may already have timed out.
            let metered = worker_grant.meter(work);
            let (status, report) = tokio::select! {
                biased;
                _ = token.cancelled() => ("stopped", String::new()),
                result = std::panic::AssertUnwindSafe(metered).catch_unwind() => match result {
                    Ok(Ok(text)) => ("completed", text),
                    Ok(Err(e)) => ("failed", e.to_string()),
                    Err(_) => ("failed", "worker panicked".into()),
                }
            };
            drop(_permit);
            if let Err(e) = room.finish(&id, status, report) {
                crate::logging::warn(&format!("gateway worker status persistence failed: {e}"));
            }
        });
        Ok(child)
    }
}

#[cfg(test)]
#[path = "swarm_recovery_tests.rs"]
mod recovery_tests;

#[cfg(test)]
#[path = "swarm_tests.rs"]
mod tests;
