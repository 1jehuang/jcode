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
    jobs: Arc<crate::tool::remote_exec::InferenceJobs>,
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

    /// A closed socket can still belong to this turn. A rotated attachment
    /// cannot, even when the session, workspace and grant all stayed the same.
    pub(super) fn still_attached(self) -> bool {
        let state = self
            .execution
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.original(&state).is_some()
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

    pub(super) fn bind_inference(&self, runtime: &dyn crate::provider::Provider) {
        let (session, dir) = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (state.session_id.clone(), state.working_dir.clone())
        };
        runtime.set_session_id(&session);
        runtime.set_working_dir(&dir);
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
        let (session_id, working_dir, generation, images, jobs) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.draining.retain(|task| !task.is_finished());
            let (images, jobs) = if let Attach::Recover(pending) = mode {
                // Recheck under the startup lock, after the authenticated GET.
                // Never let a new token abort a live or half-closed original.
                let worker = pending
                    .original(&state)
                    .context("original execution workspace is no longer attached")?;
                if !worker.task.is_finished() {
                    return Ok(state.session_id.clone());
                }
                (worker.images.clone(), worker.jobs.clone())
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
                (Arc::new(ReceiptImages::default()), Arc::default())
            };
            (
                state.session_id.clone(),
                state.working_dir.clone(),
                state.generation,
                images,
                jobs,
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
            jobs: Some(jobs.clone()),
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
            jobs,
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
mod tests;
