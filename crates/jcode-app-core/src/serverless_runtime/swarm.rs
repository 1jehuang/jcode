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
#[derive(Serialize, Deserialize)]
struct Wait {
    ids: Vec<String>,
    targets: Vec<String>,
    any: bool,
    wake: bool,
}
impl Wait {
    fn satisfied(&self, members: &BTreeMap<String, AgentInfo>) -> bool {
        let mut matches = self.ids.iter().map(|id| {
            members
                .get(id)
                .and_then(|m| m.status.as_ref())
                .is_some_and(|s| self.targets.contains(s))
        });
        if self.any {
            matches.any(|b| b)
        } else {
            matches.all(|b| b)
        }
    }
}
#[derive(Default)]
struct State {
    saved: Snapshot,
    active: HashMap<String, CancellationToken>,
    queues: HashMap<String, Weak<Mutex<Vec<SoftInterruptMessage>>>>,
}
struct Room {
    root: String,
    store: jcode_serverless::TenantStore,
    path: PathBuf,
    _lease: std::fs::File,
    state: Mutex<State>,
    limit: Arc<Semaphore>,
    spawn_lock: tokio::sync::Mutex<()>,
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

    fn room(&self, ctx: &TenantContext, session: &str) -> Result<Arc<Room>> {
        ensure!(
            !session.is_empty()
                && session
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "invalid swarm scope"
        );
        let root = scoped_session_id(ctx.tenant_id(), session);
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
        for member in saved.members.values_mut() {
            if member.status.as_deref() == Some("running") {
                member.status = Some("failed".into());
                member.detail = Some("gateway interrupted; check work before retrying".into());
                saved.notices.push(format!(
                    "{} interrupted by gateway restart",
                    member.session_id
                ));
            }
        }
        for (id, wait) in std::mem::take(&mut saved.waits) {
            if wait.wake {
                saved.notices.push(format!(
                    "Swarm wait {id} interrupted by gateway restart. Check worker status."
                ));
            }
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
        room.attach(&room.root, queue)?;
        Ok(Endpoint {
            caller: room.root.clone(),
            room,
            launch: Some((ctx.clone(), provider.clone())),
        }
        .install(registry)
        .await)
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

fn deliver(queue: &SoftInterruptQueue, content: String) {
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
        state.queues.insert(id.into(), Arc::downgrade(&queue));
        if id == self.root && !state.saved.notices.is_empty() {
            for notice in state.saved.notices.drain(..) {
                deliver(&queue, notice)
            }
            self.save(&state)?;
        }
        Ok(())
    }
    fn notify(&self, state: &mut State, notice: String) {
        if let Some(q) = state.queues.get(&self.root).and_then(Weak::upgrade) {
            deliver(&q, notice)
        } else {
            if state.saved.notices.len() >= 64 {
                state.saved.notices.remove(0);
            }
            state.saved.notices.push(notice);
        }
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
        let saved = &mut state.saved;
        let mut fired = Vec::new();
        saved.waits.retain(|id, wait| {
            let ready = wait.satisfied(&saved.members);
            if ready && wait.wake {
                fired.push(id.clone());
            }
            !ready
        });
        for id in fired {
            self.notify(&mut state, format!("Swarm wait {id} satisfied"));
        }
        self.save(&state)
    }
}

pub(crate) struct Endpoint {
    caller: String,
    room: Arc<Room>,
    // Child endpoints do not possess a launch capability.
    launch: Option<(TenantContext, Arc<dyn Provider>)>,
}
// Registry clones may outlive an agent. Only live turns and workers should
// pin the journal lease across a gateway upgrade.
struct HostedTool(Weak<Endpoint>, CommunicateTool, &'static [&'static str]);
#[async_trait::async_trait]
impl Tool for HostedTool {
    fn name(&self) -> &str {
        "swarm"
    }
    fn description(&self) -> &str {
        "Gateway swarm. Root can spawn named todo lanes in the attached workspace and stop workers. Use list, status, direct message or await_members. Completion reports reach the running parent or its next turn."
    }
    fn parameters_schema(&self) -> Value {
        let mut schema = self.1.parameters_schema();
        schema["properties"]["action"]["enum"] = serde_json::json!(self.2);
        schema
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let endpoint = self.0.upgrade().context("swarm turn ended")?;
        ensure!(ctx.session_id == endpoint.caller, "swarm session mismatch");
        let action = input["action"].as_str().context("swarm action required")?;
        ensure!(self.2.contains(&action), "unsupported hosted swarm action");
        let _guard = if action == "spawn" {
            Some(endpoint.room.spawn_lock.lock().await)
        } else {
            None
        };
        HOSTED
            .scope(endpoint.clone(), self.1.execute(input, ctx))
            .await
    }
}
impl Endpoint {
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
    async fn install(self, registry: &Registry) -> Arc<Self> {
        let endpoint = Arc::new(self);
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
        ensure!(
            self.caller == caller
                && (caller == self.room.root
                    || (!root
                        && self
                            .room
                            .state
                            .lock()
                            .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?
                            .active
                            .contains_key(caller))),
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
                agent,
                ..
            } => {
                self.check(&session_id, true)?;
                ensure!(
                    model.is_none() && working_dir.is_none(),
                    "hosted workers inherit the current model and environment"
                );
                ensure!(
                    agent.is_none(),
                    "hosted workers do not support agent definitions"
                );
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
                members.extend(
                    room.state
                        .lock()
                        .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?
                        .saved
                        .members
                        .values()
                        .cloned(),
                );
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
                    serde_json::from_value(serde_json::to_value(m)?)?;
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
                let mut state = room
                    .state
                    .lock()
                    .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
                let map = &state.saved.members;
                ensure!(
                    session_ids.iter().all(|key| map.contains_key(key)),
                    "unknown worker"
                );
                let members: Vec<_> = map
                    .values()
                    .filter(|m| session_ids.is_empty() || session_ids.contains(&m.session_id))
                    .map(|m| {
                        let status = m.status.clone().unwrap_or_else(|| "unknown".into());
                        AwaitedMemberStatus {
                            session_id: m.session_id.clone(),
                            friendly_name: m.friendly_name.clone(),
                            done: target_status.contains(&status),
                            status,
                            completion_report: m.latest_completion_report.clone(),
                        }
                    })
                    .collect();
                let wait = Wait {
                    ids: members.iter().map(|m| m.session_id.clone()).collect(),
                    targets: target_status,
                    any: mode.as_deref() == Some("any"),
                    wake: wake || notify,
                };
                let completed = members.is_empty() || wait.satisfied(map);
                let mut summary = "Member status snapshot".to_owned();
                if !completed {
                    ensure!(state.saved.waits.len() < 32, "too many pending waits");
                    let key = uuid::Uuid::new_v4().to_string();
                    summary =
                        format!("Swarm wait {key} registered. Idle delivery is on the next turn.");
                    state.saved.waits.insert(key.clone(), wait);
                    room.save(&state)?;
                    let weak = Arc::downgrade(room);
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(
                            timeout_secs.unwrap_or(3600).min(3600),
                        ))
                        .await;
                        if let Some(room) = weak.upgrade() {
                            let Ok(mut state) = room.state.lock() else {
                                crate::logging::warn(
                                    "cannot expire swarm wait: state lock poisoned",
                                );
                                return;
                            };
                            if let Some(wait) = state.saved.waits.remove(&key) {
                                if wait.wake {
                                    room.notify(&mut state, format!("Swarm wait {key} timed out"));
                                }
                                if let Err(e) = room.save(&state) {
                                    crate::logging::warn(&format!(
                                        "swarm wait persistence failed: {e}"
                                    ));
                                }
                            }
                        }
                    });
                }
                Ok(ServerEvent::CommAwaitMembersResponse {
                    id,
                    completed,
                    members,
                    summary,
                    background_started: !completed,
                })
            }
            _ => bail!("unsupported hosted swarm request"),
        }
    }
    fn spawn(&self, label: String, lane: String, prompt: &str) -> Result<String> {
        let (ctx, provider) = self
            .launch
            .as_ref()
            .context("only a coordinator can spawn")?;
        let room = self.room.clone();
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
        ensure!(
            !state
                .active
                .keys()
                .any(|key| state.saved.members[key].detail.as_ref() == Some(&lane)),
            "lane already active"
        );
        ensure!(
            state.saved.members.len() < 256,
            "session worker history limit reached"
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
        state.active.insert(child.clone(), token.clone());
        drop(state);
        let ctx = ctx.clone();
        let provider = provider.fork();
        let id = child.clone();
        tokio::spawn(async move {
            use futures::FutureExt;
            let (_binding, _permit) = (binding, permit);
            let work = async {
                let registry = serverless_registry(provider.clone()).await;
                let _endpoint = Endpoint {
                    room: room.clone(),
                    caller: id.clone(),
                    launch: None,
                }
                .install(&registry)
                .await;
                let mut session = Session::create_with_id(id.clone(), None, None);
                session.use_external_store();
                session.model = Some(provider.model());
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
                crate::tool::restrict_swarm_child(&room.root, &id)?;
                room.attach(&id, agent.soft_interrupt_queue())?;
                agent.run_once_capture(&input).await
            };
            let metered = jcode_serverless::gateway::meter_worker(&ctx, work);
            let (status, report) = tokio::select! {
                biased;
                _=token.cancelled()=>("stopped",String::new()),
                _=tokio::time::sleep(Duration::from_secs(3600))=>("failed","worker timed out".into()),
                result=std::panic::AssertUnwindSafe(metered).catch_unwind()=>match result {
                    Ok(Ok(text))=>("completed",text),
                    Ok(Err(e))=>("failed",e.to_string()),
                    Err(_)=>("failed","worker panicked".into()),
                }
            };
            if let Err(e) = room.finish(&id, status, report) {
                crate::logging::warn(&format!("gateway worker status persistence failed: {e}"));
            }
        });
        Ok(child)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{Message, StreamEvent, ToolDefinition};
    use crate::provider::EventStream;
    use serde_json::json;
    struct Mock;
    #[async_trait::async_trait]
    impl Provider for Mock {
        async fn complete(
            &self,
            messages: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> Result<EventStream> {
            let text = serde_json::to_string(messages)?;
            ensure!(text.contains("worker-test-task"), "missing lane task");
            if text.contains("block-worker") {
                std::future::pending::<()>().await;
            }
            Ok(Box::pin(futures::stream::iter(vec![
                Ok(StreamEvent::TextDelta("worker-test-finished".into())),
                Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                }),
            ])))
        }
        fn name(&self) -> &str {
            "mock-swarm"
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Mock)
        }
    }
    fn tenant(dir: &std::path::Path, id: &str) -> TenantContext {
        TenantContext::hosted(
            TenantId::remote(id).unwrap(),
            dir,
            "unused",
            &jcode_serverless::auth_proxy::TenantGrantSigner::new(
                jcode_serverless::SecretString::new("test"),
            ),
            "test",
            60,
        )
        .unwrap()
    }
    fn call(id: &str) -> ToolContext {
        ToolContext {
            session_id: id.into(),
            message_id: "msg".into(),
            tool_call_id: uuid::Uuid::new_v4().to_string(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: crate::tool::ToolExecutionMode::AgentTurn,
        }
    }
    #[tokio::test]
    async fn swarm_tenant_and_session_boundaries_and_recovery() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let a = tenant(dir.path(), "alpha");
        let b = tenant(dir.path(), "beta");
        let hub = Hub::default();
        let r = hub.room(&a, "same")?;
        let foreign = hub.room(&b, "same")?;
        let sibling = hub.room(&a, "other")?;
        assert!(Arc::ptr_eq(&r.limit, &sibling.limit));
        assert!(!Arc::ptr_eq(&r.limit, &foreign.limit));
        assert!(hub.room(&a, "../other").is_err());
        let worker = "gateway-swarm:::test";
        let token = CancellationToken::new();
        {
            let mut state = r.state.lock().unwrap();
            state.saved.members.insert(
                worker.into(),
                AgentInfo {
                    session_id: worker.into(),
                    status: Some("running".into()),
                    ..Default::default()
                },
            );
            state.active.insert(worker.into(), token.clone());
            r.save(&state)?;
        }
        for other in [foreign, sibling] {
            let session_id = other.root.clone();
            let endpoint = Endpoint {
                caller: session_id.clone(),
                room: other,
                launch: None,
            };
            for request in [
                Request::CommList {
                    id: 1,
                    session_id: r.root.clone(),
                },
                Request::CommStatus {
                    id: 2,
                    session_id: session_id.clone(),
                    target_session: worker.into(),
                },
                Request::CommStop {
                    id: 3,
                    session_id: session_id.clone(),
                    target_session: worker.into(),
                    force: Some(true),
                },
                Request::CommMessage {
                    id: 4,
                    from_session: session_id.clone(),
                    to_session: Some(r.root.clone()),
                    message: "private".into(),
                    to_swarm: None,
                    delivery: None,
                    channel: None,
                    tldr: None,
                    wake: None,
                    require_target: true,
                },
            ] {
                assert!(endpoint.dispatch(request).await.is_err());
            }
        }
        assert!(!token.is_cancelled());
        assert!(Hub::default().room(&a, "same").is_err());
        drop(r);
        let recovered = Hub::default().room(&a, "same")?;
        let state = recovered.state.lock().unwrap();
        assert_eq!(
            state.saved.members[worker].status.as_deref(),
            Some("failed")
        );
        assert_eq!(state.saved.notices.len(), 1);
        assert!(
            Hub::default()
                .room(&b, "same")?
                .state
                .lock()
                .unwrap()
                .saved
                .members
                .is_empty()
        );
        Ok(())
    }
    #[tokio::test]
    async fn swarm_upgrade_waits_for_final_report_without_replaying_worker() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = tenant(dir.path(), "alpha");
        let old = Hub::default().room(&ctx, "upgrade")?;
        let worker = "gateway-swarm:::draining";
        {
            let mut state = old.state.lock().unwrap();
            state.active.insert(worker.into(), CancellationToken::new());
            state.saved.members.insert(
                worker.into(),
                AgentInfo {
                    session_id: worker.into(),
                    status: Some("running".into()),
                    ..Default::default()
                },
            );
            old.save(&state)?;
        }
        let next = Hub::default();
        let mut pending = Box::pin(next.acquire_room(&ctx, "upgrade"));
        assert!(futures::poll!(&mut pending).is_pending());
        assert!(next.acquire_room(&ctx, "../invalid").await.is_err());
        let _other = next.acquire_room(&ctx, "unrelated").await?;
        old.finish(worker, "completed", "final report".into())?;
        drop(old);
        let resumed = tokio::time::timeout(Duration::from_secs(2), pending).await??;
        let queue = SoftInterruptQueue::default();
        resumed.attach(&resumed.root, queue.clone())?;
        resumed.attach(&resumed.root, queue.clone())?;
        assert_eq!(
            resumed.state.lock().unwrap().saved.members[worker]
                .status
                .as_deref(),
            Some("completed")
        );
        let notices = queue.lock().unwrap();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].content.contains("final report"));
        Ok(())
    }

    #[tokio::test]
    async fn hosted_spawn_rejects_agent_definitions_before_spawning() -> Result<()> {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let dir = tempfile::tempdir()?;
        let ctx = TenantContext::local(dir.path().to_owned());
        let hub = Hub::default();
        let room = hub.room(&ctx, "agentdef")?;
        let provider: Arc<dyn Provider> = Arc::new(Mock);
        let registry = serverless_registry(provider.clone()).await;
        let queue = SoftInterruptQueue::default();
        let _endpoint = hub
            .attach(&ctx, "agentdef", &registry, &provider, queue)
            .await?;
        let (client, _peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(client);
        let _disconnected = remote_exec::attach_named_session_worker_stream(
            &room.root, None, None, reader, writer, None,
        )
        .await;
        let root = &room.root;
        let before = room.state.lock().unwrap().saved.members.len();
        let input = json!({"action":"spawn", "intent":"test worker", "label":"Todo hello",
            "agent":"reviewer", "tasks":["worker-test-task hello"]});
        let err = registry
            .execute("swarm", input, call(root))
            .await
            .expect_err("agent definitions are not supported on the hosted path");
        assert!(err.to_string().contains("agent definitions"), "{err}");
        assert_eq!(room.state.lock().unwrap().saved.members.len(), before);
        let input = json!({"action":"spawn", "intent":"test worker", "label":"Todo hello",
            "tasks":["worker-test-task hello"]});
        registry.execute("swarm", input, call(root)).await?;
        assert_eq!(room.state.lock().unwrap().saved.members.len(), before + 1);
        remote_exec::unregister_session_worker(root).await;
        Ok(())
    }

    #[tokio::test]
    async fn swarm_real_registry_runs_and_stops_child() -> Result<()> {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let dir = tempfile::tempdir()?;
        let ctx = TenantContext::local(dir.path().to_owned());
        let hub = Hub::default();
        let room = hub.room(&ctx, "real")?;
        let provider: Arc<dyn Provider> = Arc::new(Mock);
        let registry = serverless_registry(provider.clone()).await;
        let queue = SoftInterruptQueue::default();
        let _endpoint = hub
            .attach(&ctx, "real", &registry, &provider, queue.clone())
            .await?;
        let (client, _peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(client);
        let _disconnected = remote_exec::attach_named_session_worker_stream(
            &room.root, None, None, reader, writer, None,
        )
        .await;
        let root = &room.root;
        let list = json!({"action":"list","intent":"list workers"});
        assert!(
            registry
                .execute("swarm", list.clone(), call("foreign"))
                .await
                .is_err()
        );
        registry.execute("swarm", list, call(root)).await?;
        for (label, expected) in [("Todo hello", "completed"), ("block-worker", "stopped")] {
            let input = json!({"action":"spawn", "intent":"test worker", "label":label,
                "tasks":[format!("worker-test-task {label}")]});
            let out = registry.execute("swarm", input, call(root)).await?;
            let id = out.metadata.unwrap()["session_id"]
                .as_str()
                .unwrap()
                .to_owned();
            if expected == "stopped" {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !room.state.lock().unwrap().queues.contains_key(&id) {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await?;
                registry.execute("swarm",json!({"action":"message","intent":"direct message", "to_session":id,"message":"test mail"}),call(root)).await?;
                registry.execute("swarm",json!({"action":"await_members","intent":"await worker", "session_ids":[id]}),call(root)).await?;
                registry
                    .execute(
                        "swarm",
                        json!({"action":"stop","intent":"stop worker","to_session":id}),
                        call(root),
                    )
                    .await?;
            }
            tokio::time::timeout(Duration::from_secs(15), async {
                while room.state.lock().unwrap().active.contains_key(&id) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await?;
            let status = registry
                .execute(
                    "swarm",
                    json!({"action":"status","intent":"check worker","to_session":id}),
                    call(root),
                )
                .await?;
            assert!(status.output.contains(expected), "{}", status.output);
            assert_eq!(crate::todo::load_todos(&id)?.len(), 1);
        }
        assert!(
            queue
                .lock()
                .unwrap()
                .iter()
                .any(|m| m.content.contains("satisfied"))
        );
        assert!(queue.lock().unwrap().iter().any(|m| {
            m.content
                .starts_with("Agent Todo-hello completed their work.\n\nFinal response:\n")
                && m.content.contains("worker-test-finished")
        }));
        assert!(queue.lock().unwrap().iter().any(|m| {
            m.content == "Agent block-worker stopped.\n\nFinal response:\nNo report captured."
        }));
        remote_exec::unregister_session_worker(root).await;
        drop(_endpoint);
        drop(room);
        // Keeping the old registry must not pin an idle room.
        let next = Hub::default();
        let _resumed =
            tokio::time::timeout(Duration::from_secs(2), next.acquire_room(&ctx, "real")).await??;
        drop(registry);
        Ok(())
    }
}
