//! Owns a reverse execution connection for exactly one application session/workspace.
use crate::tool::remote_exec::{
    ReceiptImages, WorkerLifecycle, WorkerTransport, connect_worker_to_gateway_controlled,
};
use anyhow::{Context, Result};
use jcode_provider_core::{ExecutionEnvironment, ExecutionEnvironmentState, SessionApiCost};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

// Bound even rapid rotations with long-running calls on every socket. Refuse a
// saturated turn before submission rather than drop an outstanding receipt.
const MAX_DRAINING_WORKERS: usize = 32;

struct Worker {
    task: AbortOnDropHandle<Result<()>>,
    retire: CancellationToken,
    // Retirement can precede the last write. Recovery must wait for that
    // write too, and must also wake on a worker I/O error, not just clean EOF.
    exited: CancellationToken,
    images: Arc<ReceiptImages>,
    // Polls can overtake buffered SSE. This legacy machine hint describes
    // only the attached, live worker, unlike the hosted turn's history.
    machine: Option<(u64, String)>,
}

impl Worker {
    fn accepting(&self) -> bool {
        !self.retire.is_cancelled() && !self.task.is_finished()
    }
}

enum Attach<'a> {
    Reuse,
    NewTurn(Option<WorkerTransport>),
    Recover(PendingWorker<'a>),
}

struct State {
    session_id: String,
    working_dir: PathBuf,
    worker: Option<Worker>,
    draining: Vec<AbortOnDropHandle<Result<()>>>,
    generation: u64,
    display_epoch: u64,
    // Hosted sandbox turns can proceed without this computer's reverse worker.
    // Keep their history until the next turn, auth change or workspace rebind.
    environments: Option<(u64, Vec<ExecutionEnvironment>)>,
    // The amount is session-scoped. Only its progress sequence is per leg.
    session_api_cost: Option<SessionApiCost>,
    cost_seq: Option<u64>,
    attachment: Option<(String, String)>,
    // A new submission supersedes recovery even on the same grant and URL.
    attachment_epoch: u64,
}

impl State {
    fn abort_workers(&mut self) {
        self.worker = None;
        self.draining.clear();
        self.attachment = None;
        self.environments = None;
        self.session_api_cost = None;
        self.cost_seq = None;
    }

    fn clear_display(&mut self) {
        self.environments = None;
        self.cost_seq = None;
        if let Some(worker) = &mut self.worker {
            worker.machine = None;
        }
    }
}

pub(super) struct ExecutionWorker {
    pub(super) client_env: uuid::Uuid,
    pub(super) warmup: super::prewarm::Warmup,
    state: Mutex<State>,
    startup: tokio::sync::Mutex<()>,
}

/// Pinned before delivery. Only this turn's own recovery may rotate its
/// authentication without revoking unrelated sockets still returning results.
#[derive(Clone, Copy)]
pub(super) struct PendingWorker<'a> {
    execution: &'a ExecutionWorker,
    gateway: &'a str,
    session: &'a str,
    turn_id: &'a str,
    generation: u64,
    epoch: u64,
}

impl PendingWorker<'_> {
    fn original<'s>(&self, state: &'s State) -> Option<&'s Worker> {
        (state.generation == self.generation
            && state.session_id == self.session
            && state.attachment_epoch == self.epoch
            && state.attachment.as_ref()?.0 == self.gateway)
            .then_some(state.worker.as_ref()?)
    }

    pub(super) fn disconnected(self) -> bool {
        let state = self
            .execution
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.original(&state)
            .is_some_and(|worker| worker.task.is_finished())
    }

    pub(super) async fn wait_for_exit(self) -> bool {
        let exited = {
            let state = self
                .execution
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(worker) = self.original(&state) else {
                return false;
            };
            worker.exited.clone()
        };
        exited.cancelled().await;
        true
    }

    pub(super) async fn reconnect(self, authenticated_grant: &str) -> Result<()> {
        self.execution
            .ensure_ready_inner(self.gateway, authenticated_grant, Attach::Recover(self))
            .await
            .map(|_| ())
    }
}

/// Owned by the progress forwarder, not the longer-lived reverse socket.
/// A cancelled/retiring call must not mark the next call idle or write its data.
pub(super) struct TurnObservation {
    execution: Arc<ExecutionWorker>,
    generation: u64,
    epoch: u64,
}

impl TurnObservation {
    fn update(&self, edit: impl FnOnce(&mut State)) {
        let mut state = self
            .execution
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if state.generation == self.generation && state.display_epoch == self.epoch {
            edit(&mut state);
        }
    }

    pub(super) fn progress(&self, progress: &super::Progress) {
        use super::Progress;
        let frame = match progress {
            Progress::Handoff => {
                self.update(State::clear_display);
                return;
            }
            Progress::Snapshot(frame) | Progress::Delta { frame, .. } => frame,
            Progress::Connection(..) => return,
        };
        if frame.execution_machine.is_none()
            && frame.execution_environments.is_none()
            && frame.session_api_cost.is_none()
        {
            return;
        }
        // Clear and replacement are ordered per field, not per frame. A sparse
        // machine-only update must never consume a history update's sequence.
        self.update(|state| {
            if let Some(name) = &frame.execution_machine
                && let Some(worker) = state.worker.as_mut()
                && worker
                    .machine
                    .as_ref()
                    .is_none_or(|(prior, _)| *prior < frame.seq)
            {
                worker.machine = Some((frame.seq, name.clone()));
            }
            if let Some(rows) = &frame.execution_environments
                && state
                    .environments
                    .as_ref()
                    .is_none_or(|(prior, _)| *prior < frame.seq)
            {
                state.environments = Some((frame.seq, rows.clone()));
            }
            if let Some(cost) = frame.session_api_cost
                && state.cost_seq.is_none_or(|prior| prior < frame.seq)
            {
                state.session_api_cost = Some(cost);
                state.cost_seq = Some(frame.seq);
            }
        });
    }

    // The receiver is drained before this authoritative terminal snapshot.
    pub(super) fn finish(&self, cost: Option<SessionApiCost>) {
        self.update(|state| state.session_api_cost = cost);
    }
}

impl Drop for TurnObservation {
    fn drop(&mut self) {
        self.update(|state| {
            if let Some((_, rows)) = &mut state.environments {
                for row in rows {
                    if row.state == ExecutionEnvironmentState::Busy {
                        row.state = ExecutionEnvironmentState::Idle;
                    }
                }
            }
        });
    }
}

impl ExecutionWorker {
    pub(super) fn new(working_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            client_env: uuid::Uuid::new_v4(),
            warmup: Default::default(),
            state: Mutex::new(State {
                session_id: format!("sess_{}", uuid::Uuid::new_v4()),
                working_dir,
                worker: None,
                draining: Vec::new(),
                generation: 0,
                display_epoch: 0,
                environments: None,
                session_api_cost: None,
                cost_seq: None,
                attachment: None,
                attachment_epoch: 0,
            }),
            startup: tokio::sync::Mutex::new(()),
        })
    }

    pub(super) fn generation(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .generation
    }

    #[cfg(test)]
    pub(super) fn session_binding(&self) -> (String, u64) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (state.session_id.clone(), state.generation)
    }

    pub(super) fn machine(&self) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let worker = state.worker.as_ref()?;
        let (_, name) = worker.machine.as_ref()?;
        (worker.accepting() && !name.is_empty()).then(|| name.clone())
    }

    pub(super) fn environments(&self, session_id: &str) -> Option<Vec<ExecutionEnvironment>> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (_, rows) = state.environments.as_ref()?;
        (state.session_id == session_id).then(|| rows.clone())
    }

    pub(super) fn session_api_cost(&self, session_id: &str) -> Option<SessionApiCost> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (state.session_id == session_id).then_some(state.session_api_cost?)
    }

    pub(super) fn take_images(
        &self,
        call: &crate::message::ToolCall,
        receipt: &str,
    ) -> Vec<crate::tool::ToolImage> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .worker
            .as_ref()
            .map_or_else(Vec::new, |w| w.images.take(call, receipt))
    }

    pub(super) fn observe_turn(self: &Arc<Self>) -> (String, u64, TurnObservation) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.display_epoch = state.display_epoch.wrapping_add(1);
        state.environments = None;
        state.cost_seq = None;
        let observation = TurnObservation {
            execution: self.clone(),
            generation: state.generation,
            epoch: state.display_epoch,
        };
        (state.session_id.clone(), state.generation, observation)
    }

    pub(super) fn clear_display(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.display_epoch = state.display_epoch.wrapping_add(1);
        state.clear_display();
        state.session_api_cost = None;
    }

    pub(super) fn fork(&self) -> Arc<Self> {
        Self::new(
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .working_dir
                .clone(),
        )
    }

    pub(super) fn set_session_id(&self, session_id: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.session_id == session_id {
            return false;
        }
        state.abort_workers();
        state.generation = state.generation.wrapping_add(1);
        state.session_id = session_id.to_string();
        true
    }

    pub(super) fn set_working_dir(&self, dir: &Path) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.working_dir != dir {
            state.abort_workers();
            state.generation = state.generation.wrapping_add(1);
            state.working_dir = dir.to_path_buf();
        }
    }

    /// Recheck after a capability probe or account sync. A dead connection
    /// can still be safely replaced before submitting the request.
    pub(super) async fn ensure_ready(&self, gateway: &str, grant: &str) -> Result<String> {
        self.ensure_ready_inner(gateway, grant, Attach::Reuse).await
    }

    /// A surviving TCP socket can still point to a draining gateway generation.
    /// Attach through the current endpoint before each new turn rather than
    /// discovering missing tools after inference has already started. Never
    /// retry or replay an already submitted turn here.
    pub(super) async fn ensure_ready_for_turn(&self, gateway: &str, grant: &str) -> Result<String> {
        self.attach_for_turn(gateway, grant, None).await
    }

    pub(super) async fn attach_for_turn(
        &self,
        gateway: &str,
        grant: &str,
        prepared: Option<WorkerTransport>,
    ) -> Result<String> {
        self.ensure_ready_inner(gateway, grant, Attach::NewTurn(prepared))
            .await
    }

    /// Only a device attached with the original submission grant is eligible.
    pub(super) fn pending_worker<'a>(
        &'a self,
        gateway: &'a str,
        grant: &str,
        session: &'a str,
        generation: u64,
        turn_id: &'a str,
    ) -> Option<PendingWorker<'a>> {
        if !jcode_serverless::gateway::valid_session_id(session)
            || !jcode_serverless::gateway::valid_session_id(turn_id)
        {
            return None;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let pending = PendingWorker {
            execution: self,
            gateway,
            session,
            turn_id,
            generation,
            epoch: state.attachment_epoch,
        };
        pending.original(&state)?;
        (state.attachment.as_ref()?.1 == grant).then_some(pending)
    }

    async fn ensure_ready_inner(
        &self,
        gateway: &str,
        grant: &str,
        mode: Attach<'_>,
    ) -> Result<String> {
        let _startup = self.startup.lock().await;
        let (session_id, working_dir, generation, images) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.draining.retain(|task| !task.is_finished());
            let images = if let Attach::Recover(pending) = mode {
                // Recheck under the startup lock, after the authenticated GET.
                // Never let a new token abort a live or half-closed original.
                let worker = pending
                    .original(&state)
                    .context("original execution workspace is no longer attached")?;
                if !worker.task.is_finished() {
                    return Ok(state.session_id.clone());
                }
                worker.images.clone()
            } else {
                let same_attachment = state
                    .attachment
                    .as_ref()
                    .is_some_and(|(url, token)| url == gateway && token == grant);
                state.worker.take_if(|worker| worker.task.is_finished());
                if !same_attachment {
                    // A different preflight grant or endpoint revokes every
                    // prior generation, unlike authenticated in-turn renewal.
                    state.abort_workers();
                } else if matches!(mode, Attach::Reuse)
                    && state.worker.as_ref().is_some_and(Worker::accepting)
                {
                    return Ok(state.session_id.clone());
                } else {
                    anyhow::ensure!(
                        state.worker.is_none() || state.draining.len() < MAX_DRAINING_WORKERS,
                        "too many execution workers still returning results before turn submission"
                    );
                    if let Some(worker) = state.worker.take() {
                        worker.retire.cancel();
                        state.draining.push(worker.task);
                    }
                    // Keep the binding even if the next upgrade fails. A later
                    // change of grant/URL must still revoke these retiring tasks.
                }
                state.attachment_epoch = state.attachment_epoch.wrapping_add(1);
                Arc::new(ReceiptImages::default())
            };
            (
                state.session_id.clone(),
                state.working_dir.clone(),
                state.generation,
                images,
            )
        };
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let gateway = gateway.to_string();
        let grant = grant.to_string();
        let attachment = (gateway.clone(), grant.clone());
        let sid = session_id.clone();
        let dir = working_dir.clone();
        let client_env = self.client_env;
        let retire = CancellationToken::new();
        let exited = CancellationToken::new();
        let exit = exited.clone().drop_guard();
        let mut lifecycle = WorkerLifecycle {
            ready: Some(ready_tx),
            retire: retire.clone(),
            images: Some(images.clone()),
            recovery: None,
            prepared: None,
        };
        let admit = match mode {
            Attach::Recover(pending) => {
                let (admit, accepted) = tokio::sync::oneshot::channel();
                lifecycle.recovery = Some((pending.turn_id.to_owned(), accepted));
                Some(admit)
            }
            Attach::NewTurn(prepared) => {
                lifecycle.prepared = prepared;
                None
            }
            Attach::Reuse => None,
        };
        let mut task = AbortOnDropHandle::new(tokio::spawn(async move {
            let _exit = exit;
            connect_worker_to_gateway_controlled(
                &gateway,
                &sid,
                &grant,
                Some(&dir),
                client_env,
                lifecycle,
            )
            .await
        }));
        match tokio::time::timeout(std::time::Duration::from_secs(15), ready_rx).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                let outcome = (&mut task).await.context("execution worker task failed")?;
                outcome.context("execution worker failed before readiness")?;
                anyhow::bail!("execution worker closed before readiness");
            }
            Err(error) => {
                return Err(error)
                    .context("execution worker attachment timed out after 15 seconds");
            }
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.generation != generation
            || state.session_id != session_id
            || state.working_dir != working_dir
        {
            anyhow::bail!("session or workspace changed during execution worker attachment");
        }
        // EOF may race the ready signal. Keep ownership of a flushing task so
        // its receipts survive, but never report that socket ready for reuse.
        let worker = Worker {
            task,
            retire,
            exited,
            images,
            machine: None,
        };
        let accepting = worker.accepting();
        state.worker = Some(worker);
        state.attachment = Some(attachment);
        // The new gateway can send work in the same packet as HTTP 101.
        // Accept it only after rechecking and installing the original binding.
        if !accepting || admit.is_some_and(|tx| tx.send(()).is_err()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "execution worker disconnected before turn submission",
            )
            .into());
        }
        Ok(session_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{Message, StreamEvent, ToolDefinition};
    use crate::provider::{EventStream, NativeToolResult, NativeToolResultSender, Provider};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::{Duration, timeout};

    fn attach_fixture(execution: &ExecutionWorker) {
        execution.state.lock().unwrap().worker = Some(Worker {
            task: AbortOnDropHandle::new(tokio::spawn(std::future::pending())),
            retire: CancellationToken::new(),
            exited: CancellationToken::new(),
            images: Default::default(),
            machine: None,
        });
    }

    #[tokio::test]
    async fn execution_machine_cannot_cross_handoff_or_attachment_boundaries() {
        use super::super::Progress;
        let execution = ExecutionWorker::new(PathBuf::new());
        let frame = |seq, machine: &str| {
            Progress::Snapshot(jcode_serverless::gateway::LiveTurnProgress {
                seq,
                execution_machine: Some(machine.into()),
                ..Default::default()
            })
        };
        attach_fixture(&execution);
        let (_, _, observation) = execution.observe_turn();
        observation.progress(&frame(4, "desk"));
        observation.progress(&frame(3, "stale"));
        assert_eq!(execution.machine().as_deref(), Some("desk"));
        observation.progress(&Progress::Handoff);
        assert!(execution.machine().is_none());
        observation.progress(&frame(1, "jcode-cloud"));
        assert_eq!(execution.machine().as_deref(), Some("jcode-cloud"));
        execution.set_session_id("another-session");
        attach_fixture(&execution);
        observation.progress(&frame(5, "stale"));
        let (_, _, next) = execution.observe_turn();
        next.progress(&Progress::Snapshot(Default::default()));
        assert!(execution.machine().is_none());
    }

    #[tokio::test]
    async fn session_api_cost_is_display_only_and_scoped_to_the_observed_session() {
        use super::super::Progress;
        use serde_json::json;
        let execution = ExecutionWorker::new(PathBuf::new());
        let frame = |seq: u64, nanos: &str| {
            let progress = serde_json::from_value::<jcode_serverless::gateway::LiveTurnProgress>(
                json!({"seq":seq, "session_api_cost":{"nanos":nanos}}),
            )
            .unwrap();
            assert!(!progress.observed_work());
            Progress::Snapshot(progress)
        };
        let (session, _, first) = execution.observe_turn();
        let current = || execution.session_api_cost(&session).map(|v| v.nanos);
        first.progress(&frame(9, "400"));
        first.progress(&frame(9, "399"));
        first.progress(&frame(8, "398"));
        first.progress(&frame(10, "0401"));
        assert_eq!(current(), Some(400));
        assert_eq!(execution.session_api_cost("other"), None);
        first.progress(&Progress::Handoff);
        first.progress(&frame(1, "560"));
        assert_eq!(current(), Some(560));
        let (_, _, second) = execution.observe_turn();
        first.finish(None);
        assert_eq!(current(), Some(560));
        second.progress(&frame(1, "600"));
        first.progress(&frame(20, "999"));
        assert_eq!(current(), Some(600));
        execution.clear_display();
        second.progress(&frame(10, "700"));
        assert_eq!(current(), None);
        let (_, _, third) = execution.observe_turn();
        third.progress(&frame(1, "800"));
        execution.set_session_id("other");
        third.finish(Some(SessionApiCost {
            nanos: 900,
            partial: false,
        }));
        assert_eq!(execution.session_api_cost("other"), None);
    }

    #[tokio::test]
    async fn execution_environments_cannot_cross_turn_auth_or_workspace_boundaries() {
        use super::super::Progress;
        use serde_json::{Value, json};
        let execution = ExecutionWorker::new(PathBuf::new());
        let frame = |seq: u64, rows: Value| {
            let poll =
                serde_json::from_value::<jcode_serverless::gateway::LiveTurnProgress>(json!({
                    "seq":seq, "execution_environments":rows
                }))
                .unwrap();
            assert!(!poll.observed_work());
            Progress::Snapshot(poll)
        };
        let rows = json!([{"kind":"device","name":"desk","state":"busy"}]);
        // The initial turn can use the hosted sandbox with no local socket.
        let (session, _, first) = execution.observe_turn();
        let current = || serde_json::to_value(execution.environments(&session)).unwrap();
        first.progress(&frame(7, rows.clone()));
        first.progress(&frame(7, json!([])));
        first.progress(&frame(
            8,
            json!([{"kind":"bad","name":"/private","state":"busy"}]),
        ));
        assert_eq!(current(), rows);
        first.progress(&frame(9, json!([])));
        first.progress(&frame(8, rows.clone()));
        assert_eq!(current(), json!([]));
        first.progress(&Progress::Handoff);
        assert!(current().is_null());
        first.progress(&frame(1, rows.clone()));
        assert_eq!(current(), rows);

        // Even within the same workspace, closing or receiving a delayed poll
        // from a superseded stream must not affect its successor.
        let (_, _, second) = execution.observe_turn();
        assert!(current().is_null());
        attach_fixture(&execution);
        second.progress(&frame(1, rows.clone()));
        first.progress(&frame(20, json!([])));
        drop(first);
        assert_eq!(current(), rows);
        execution.clear_display();
        second.progress(&frame(2, rows.clone()));
        assert!(current().is_null());

        let (_, _, rebound) = execution.observe_turn();
        rebound.progress(&frame(1, rows.clone()));
        execution.set_working_dir(Path::new("other"));
        attach_fixture(&execution);
        rebound.progress(&frame(2, rows));
        assert!(current().is_null());
    }

    async fn headers(stream: &mut BufReader<TcpStream>) -> String {
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            headers.push_str(&line);
            if line == "\r\n" {
                return headers;
            }
        }
    }

    #[tokio::test]
    async fn standalone_retrying_worker_does_not_offer_idle_close() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let task = tokio::spawn(async move {
            crate::tool::remote_exec::connect_worker_to_gateway(&addr, "session", "grant", None)
                .await
        });
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let request = headers(&mut socket).await;
        assert!(request.contains(jcode_serverless::gateway::CAP_EXEC_WORKER_V1));
        assert!(!request.contains(jcode_serverless::gateway::CAP_IDLE_CLOSE_V1));
        assert!(!request.contains(jcode_serverless::gateway::TURN_ID_HEADER));
        drop(socket);
        assert!(task.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn worker_repair_rejects_invalid_turn_headers_before_connecting() {
        for id in [
            "",
            "../turn",
            "turn\t",
            "turn\0",
            "t\r\nx-injected: bad",
            &"a".repeat(129),
        ] {
            let error = connect_worker_to_gateway_controlled(
                "127.0.0.1:0",
                "session",
                "grant",
                None,
                uuid::Uuid::new_v4(),
                WorkerLifecycle {
                    recovery: Some((id.into(), tokio::sync::oneshot::channel().1)),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
            assert_eq!(error.to_string(), "invalid execution worker upgrade header");
        }
    }

    #[tokio::test]
    async fn renewed_grant_reconnects_even_while_old_worker_is_live() {
        assert_reattaches(["old-grant", "renewed-grant"], false).await;
    }

    #[tokio::test]
    async fn new_turn_reattaches_to_current_gateway_even_with_same_grant() {
        assert_reattaches(["same-grant", "same-grant"], true).await;
    }

    async fn assert_reattaches(grants: [&'static str; 2], fresh_turn: bool) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let execution = ExecutionWorker::new(std::env::current_dir().unwrap());
        let server = tokio::spawn(async move {
            let mut previous: Option<BufReader<TcpStream>> = None;
            for grant in grants {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let request = headers(&mut socket).await;
                assert!(request.contains(&format!(
                    "{}: {grant}",
                    jcode_serverless::auth_proxy::GRANT_HEADER
                )));
                socket.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
                if let Some(mut previous) = previous.take() {
                    let mut line = String::new();
                    assert_eq!(previous.read_line(&mut line).await.unwrap(), 0);
                }
                previous = Some(socket);
            }
            let mut line = String::new();
            assert_eq!(previous.unwrap().read_line(&mut line).await.unwrap(), 0);
        });
        let sid = execution.ensure_ready(&gateway, grants[0]).await.unwrap();
        let generation = execution.generation();
        // Recovery must reuse the live socket. The server accepts exactly
        // two connections, with the second reserved for normal rotation.
        let pending = execution
            .pending_worker(&gateway, grants[0], &sid, generation, "turn")
            .unwrap();
        assert!(!pending.disconnected());
        pending.reconnect("refreshed").await.unwrap();
        for (url, grant, session, epoch) in [
            (gateway.as_str(), grants[0], "other", generation),
            (&gateway, grants[0], &sid, generation + 1),
            (&gateway, "different-grant", &sid, generation),
            ("other-gateway", grants[0], &sid, generation),
        ] {
            assert!(
                execution
                    .pending_worker(url, grant, session, epoch, "turn")
                    .is_none()
            );
        }
        if fresh_turn {
            execution
                .ensure_ready_for_turn(&gateway, grants[1])
                .await
                .unwrap();
        } else {
            execution.ensure_ready(&gateway, grants[1]).await.unwrap();
        }
        let error = pending.reconnect("refreshed").await.unwrap_err();
        assert!(error.to_string().contains("no longer attached"));
        drop(execution);
        tokio::time::timeout(std::time::Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn worker_repair_stale_upgrade_cannot_admit_a_coalesced_request() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let execution = ExecutionWorker::new(dir.path().to_owned());
        let old = turn_socket(&execution, &listener, "grant").await;
        let (session, generation) = execution.session_binding();
        let pending = execution
            .pending_worker(&gateway, "grant", &session, generation, "turn")
            .unwrap();
        drop(old);
        assert!(
            timeout(Duration::from_secs(5), pending.wait_for_exit())
                .await
                .unwrap()
        );
        let attach = pending.reconnect("renewed");
        tokio::pin!(attach);
        assert!(futures::poll!(&mut attach).is_pending());
        let (stream, _) = timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut peer = BufReader::new(stream);
        headers(&mut peer).await;
        execution.set_working_dir(&dir.path().join("other"));
        execution.set_working_dir(dir.path());
        // Deliberately leave the attachment future unpolled. The socket task
        // cannot admit even a probe before the owner has rechecked the binding.
        peer.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\n{\"type\":\"probe_env\",\"id\":1,\"health_only\":true,\"working_dir\":null}\n").await.unwrap();
        assert!(
            timeout(
                Duration::from_millis(150),
                peer.read_line(&mut String::new())
            )
            .await
            .is_err()
        );
        assert!(
            attach
                .await
                .unwrap_err()
                .to_string()
                .contains("changed during")
        );
        assert!(reply(&mut peer).await.is_none());
    }

    #[tokio::test]
    async fn workspace_aba_change_rejects_inflight_attachment() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let original = std::env::current_dir().unwrap();
        let execution = ExecutionWorker::new(original.clone());
        let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            headers(&mut socket).await;
            accepted_tx.send(()).unwrap();
            release_rx.await.unwrap();
            socket.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
            let mut line = String::new();
            assert_eq!(socket.read_line(&mut line).await.unwrap(), 0);
        });
        let attach = tokio::spawn({
            let execution = execution.clone();
            async move { execution.ensure_ready(&gateway, "grant").await }
        });
        accepted_rx.await.unwrap();
        execution.set_working_dir(&original.join("other"));
        execution.set_working_dir(&original);
        release_tx.send(()).unwrap();
        assert!(
            attach
                .await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("changed during")
        );
        assert!(execution.state.lock().unwrap().worker.is_none());
        tokio::time::timeout(std::time::Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn forks_use_independent_uuid_sessions() {
        let original = ExecutionWorker::new(PathBuf::from("/tmp"));
        original.set_session_id("actual_application_session");
        let a = original.fork();
        let b = original.fork();
        let a = a.state.lock().unwrap();
        let b = b.state.lock().unwrap();
        assert_ne!(a.session_id, b.session_id);
        assert_ne!(a.session_id, "actual_application_session");
        uuid::Uuid::parse_str(a.session_id.strip_prefix("sess_").unwrap()).unwrap();
        assert_eq!(a.working_dir, PathBuf::from("/tmp"));
    }

    #[tokio::test]
    async fn reverse_worker_ready_bound_reconnect_and_drop() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let workspace = tempfile::tempdir().unwrap();
        let execution = ExecutionWorker::new(workspace.path().to_path_buf());
        execution.set_session_id("actual_mobile_session");
        let expected_dir = workspace.path().to_path_buf();
        let mut bus_events = crate::bus::Bus::global().subscribe();
        let (close_tx, close_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            for attempt in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let request = headers(&mut stream).await;
                assert!(
                    request.starts_with("POST /v1/sessions/actual_mobile_session/worker HTTP/1.1")
                );
                assert!(request.contains(&format!(
                    "{}: {}",
                    jcode_serverless::gateway::WORKDIR_HEADER,
                    expected_dir.display()
                )));
                assert!(request.contains(jcode_serverless::gateway::CAP_IDLE_CLOSE_V1));
                // Coalescing a frame with upgrade headers must not lose it.
                stream.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n{\"type\":\"probe_env\",\"id\":42,\"working_dir\":\"/wrong-directory\"}\n").await.unwrap();
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let frame: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(frame["type"], "env_info");
                assert_eq!(
                    frame["info"]["working_dir"],
                    expected_dir.to_string_lossy().as_ref()
                );
                let call = serde_json::json!({
                    "type": "call", "id": 43, "name": "write",
                    "input": {"file_path": "worker-scope.txt", "content": "bound workspace"},
                    "session_id": "spoofed_session", "message_id": "m", "tool_call_id": "tc",
                    "working_dir": "/wrong-directory"
                });
                worker_write_frame(&mut stream, call).await;
                line.clear();
                stream.read_line(&mut line).await.unwrap();
                let frame: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(frame["type"], "result");
                assert!(frame["error"].is_null(), "{frame}");
                assert_eq!(
                    std::fs::read_to_string(expected_dir.join("worker-scope.txt")).unwrap(),
                    "bound workspace"
                );
                let mut saw_bound_session = false;
                while let Ok(event) = bus_events.try_recv() {
                    if let crate::bus::BusEvent::FileTouch(touch) = event {
                        if touch.path == expected_dir.join("worker-scope.txt") {
                            assert_eq!(touch.session_id, "actual_mobile_session");
                            saw_bound_session = true;
                        }
                    }
                }
                assert!(
                    saw_bound_session,
                    "worker must publish actual bound session, not frame session"
                );
                if attempt == 1 {
                    let _ = close_tx.send(());
                    let mut line = String::new();
                    assert_eq!(
                        stream.read_line(&mut line).await.unwrap(),
                        0,
                        "dropping provider must close worker"
                    );
                    return;
                }
            }
        });
        assert_eq!(
            execution.ensure_ready(&gateway, "grant").await.unwrap(),
            "actual_mobile_session"
        );
        // Wait on task completion, not an arbitrary reconnect delay.
        let worker = execution.state.lock().unwrap().worker.take().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !worker.task.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        execution.state.lock().unwrap().worker = Some(worker);
        execution.ensure_ready(&gateway, "grant").await.unwrap();
        close_rx.await.unwrap();
        drop(execution);
        tokio::time::timeout(std::time::Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }

    async fn worker_write_frame(stream: &mut BufReader<TcpStream>, frame: serde_json::Value) {
        stream
            .get_mut()
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn turn_socket(
        execution: &ExecutionWorker,
        listener: &TcpListener,
        grant: &str,
    ) -> BufReader<TcpStream> {
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        upgraded_socket(listener, execution.ensure_ready_for_turn(&gateway, grant)).await
    }

    async fn upgraded_socket<T>(
        listener: &TcpListener,
        ready: impl Future<Output = Result<T>>,
    ) -> BufReader<TcpStream> {
        let upgrade = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            headers(&mut stream).await;
            stream
                .get_mut()
                .write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\n")
                .await
                .unwrap();
            stream
        };
        tokio::pin!(ready);
        assert!(
            futures::poll!(&mut ready).is_pending(),
            "reused an old socket"
        );
        let (ready, socket) = tokio::join!(ready, timeout(Duration::from_secs(10), upgrade));
        ready.unwrap();
        socket.expect("expected a new worker socket")
    }

    async fn reply(peer: &mut BufReader<TcpStream>) -> Option<serde_json::Value> {
        let mut line = String::new();
        let n = timeout(Duration::from_secs(5), peer.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        (n > 0).then(|| serde_json::from_str(&line).unwrap())
    }

    // A callback is an observable acceptance barrier and stays pending until
    // its receipt or cancellation. No shell, timing delays or live provider.
    #[derive(Clone)]
    struct Callback(NativeToolResultSender);

    #[async_trait::async_trait]
    impl Provider for Callback {
        fn name(&self) -> &str {
            "drain-test"
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(self.clone())
        }
        fn handles_tools_internally(&self) -> bool {
            true
        }
        fn native_result_sender(&self) -> Option<NativeToolResultSender> {
            Some(self.0.clone())
        }
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> Result<EventStream> {
            use jcode_message_types::cache::{CacheObservation, WireInput};
            Ok(Box::pin(futures::stream::iter([
                Ok(StreamEvent::MeteredCost(Some(50))),
                Ok(StreamEvent::CacheObservation(CacheObservation::Input(
                    WireInput {
                        system: Some(1),
                        tools: Some(2),
                        items: vec![3],
                    },
                ))),
                Ok(StreamEvent::NativeToolCall {
                    request_id: "pending".into(),
                    tool_name: "read".into(),
                    input: serde_json::json!({}),
                }),
            ])))
        }
    }

    async fn pending_callback(
        execution: &ExecutionWorker,
        peer: &mut BufReader<TcpStream>,
        id: u64,
    ) -> tokio::sync::mpsc::Receiver<NativeToolResult> {
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let provider: Arc<dyn Provider> = Arc::new(Callback(tx));
        let session = execution.state.lock().unwrap().session_id.clone();
        let (models, _) = tokio::sync::watch::channel(Default::default());
        let binding = super::super::inference::Binding::new(&session, &provider, models);
        worker_write_frame(
            peer,
            serde_json::json!({
                "type": "infer", "id": id, "binding": binding.0, "messages": [], "tools": [],
                "system": "", "callback_v1": {"owns_loop": false, "handles_tools": true}
            }),
        )
        .await;
        // The provider's input hashes must not precede the callback on the wire.
        let frame = reply(peer).await.unwrap();
        assert_eq!(frame["type"], "infer_callback", "{frame}");
        assert_eq!(frame["id"], id);
        rx
    }

    mod rotation;

    #[tokio::test]
    async fn changing_workspace_aborts_previous_worker() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            headers(&mut stream).await;
            stream
                .get_mut()
                .write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\n")
                .await
                .unwrap();
            let mut line = String::new();
            assert_eq!(stream.read_line(&mut line).await.unwrap(), 0);
        });
        let execution = ExecutionWorker::new(std::env::current_dir().unwrap());
        execution.ensure_ready(&gateway, "grant").await.unwrap();
        execution.set_working_dir(Path::new("/new-workspace"));
        assert!(execution.state.lock().unwrap().worker.is_none());
        tokio::time::timeout(std::time::Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn rejected_attachment_fails_closed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            headers(&mut stream).await;
            stream
                .get_mut()
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            // A failed attach must never submit a turn or silently run a local model.
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(100), listener.accept())
                    .await
                    .is_err()
            );
        });
        let execution = ExecutionWorker::new(std::env::current_dir().unwrap());
        let error = execution.ensure_ready(&gateway, "grant").await.unwrap_err();
        assert!(format!("{error:#}").contains("403 Forbidden"));
        assert!(execution.state.lock().unwrap().worker.is_none());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn provider_reattaches_after_preflight_disconnect_before_only_turn() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        for scoped in [false, true] {
            let _policy = crate::tool::register_session_tool_policy(
                "mobile_session",
                scoped.then(|| ["read".to_owned()].into()),
                Default::default(),
            );
            tokio::time::timeout(Duration::from_secs(15), check_preflight_reattach(scoped))
                .await
                .unwrap();
        }
    }

    async fn check_preflight_reattach(scoped: bool) {
        use futures::StreamExt;
        use tokio::io::AsyncReadExt;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let execution = ExecutionWorker::new(std::env::current_dir().unwrap());
        let check = Arc::clone(&execution);
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut worker = BufReader::new(stream);
            assert!(
                headers(&mut worker)
                    .await
                    .starts_with("POST /v1/sessions/mobile_session/worker ")
            );
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
                    .await
                    .is_err(),
                "turn submitted before worker upgrade"
            );
            worker.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let mut health = BufReader::new(stream);
            assert!(headers(&mut health).await.starts_with("GET /health "));
            // Hold the preflight response until the initial worker has exited.
            drop(worker);
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !check
                    .state
                    .lock()
                    .unwrap()
                    .worker
                    .as_ref()
                    .unwrap()
                    .task
                    .is_finished()
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            drop(check);
            let body = if scoped {
                r#"{"capabilities":["turn_context.v1","turns.cancel.v1","tool_scope.v1"]}"#
            } else {
                r#"{"capabilities":["turn_context.v1","turns.cancel.v1"]}"#
            };
            health.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let mut worker = BufReader::new(stream);
            assert!(
                headers(&mut worker)
                    .await
                    .starts_with("POST /v1/sessions/mobile_session/worker ")
            );
            worker.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let mut turn = BufReader::new(stream);
            let head = headers(&mut turn).await;
            let path = if scoped { "scoped-turn" } else { "turn" };
            assert!(head.starts_with(&format!("POST /v1/sessions/mobile_session/{path} ")));
            let len = head
                .lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            let mut body = vec![0; len];
            turn.read_exact(&mut body).await.unwrap();
            let request: jcode_serverless::gateway::TurnRequest =
                serde_json::from_slice(&body).unwrap();
            assert_eq!(
                request.tool_scope().cloned(),
                scoped.then(|| jcode_serverless::gateway::ToolScope::Only(vec!["read".to_owned()]))
            );
            let body = r#"{"response":"remote agent response"}"#;
            turn.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            let mut line = String::new();
            assert_eq!(worker.read_line(&mut line).await.unwrap(), 0);
        });
        let provider = super::super::ServerlessGatewayProvider {
            inference: None,
            gateway_url: gateway,
            grant: "grant".to_string(),
            grant_lifecycle: None,
            selection: std::sync::Mutex::new(super::super::exact_route::Selection::new(
                "anthropic".into(),
            )),
            serving: Default::default(),
            interrupts: Default::default(),
            execution,
        };
        provider.set_session_id("mobile_session");
        assert!(provider.owns_agent_loop());
        let mut events = provider
            .complete(
                &[crate::message::Message::user("hello")],
                &[],
                "",
                Some("upstream_resume_not_session"),
            )
            .await
            .unwrap();
        assert!(
            matches!(events.next().await.unwrap().unwrap(), crate::message::StreamEvent::TextDelta(text) if text == "remote agent response")
        );
        drop(events);
        drop(provider);
        tokio::time::timeout(std::time::Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn stalled_upgrade_has_bounded_startup_and_cancels_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let attempt = tokio::spawn(async move {
            let execution = ExecutionWorker::new(std::env::current_dir().unwrap());
            execution.ensure_ready(&gateway, "grant").await
        });
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        headers(&mut stream).await;
        // The handshake above is real socket I/O, so the clock must stay live
        // until it completes; a start_paused runtime can auto-advance straight
        // to the 15s attachment deadline while the connect is still in flight
        // and abort the worker before the request is ever read. From here the
        // peer is stalled and only the attachment deadline remains, so the
        // paused clock makes the startup bound deterministic.
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(16)).await;
        assert!(
            attempt
                .await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("timed out")
        );
        tokio::time::resume();
        let mut line = String::new();
        assert_eq!(stream.read_line(&mut line).await.unwrap(), 0);
    }
}
