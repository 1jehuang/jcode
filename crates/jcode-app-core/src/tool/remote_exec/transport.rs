//! A connection owns one request table. Registration, cancellation, terminal
//! delivery and disconnect all use the same lock. A stale reply can never be
//! routed to the currently selected worker or to a different kind of RPC.
#[cfg(test)]
pub(super) use super::wire::read_frame;
use super::*;
use futures::FutureExt;
use std::collections::HashSet;
use std::time::Duration;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

// Retirement is best-effort, not a second I/O deadline. With 8 KiB reads a
// full Tokio budget currently covers about 1 MiB. Allow enough cooperative
// yields for a buffered 20 MiB image after base64 expansion and trailing
// receipts. A real I/O Pending still stops the drain immediately.
const FINAL_READ_POLLS: usize = 32;
// Independently bound tiny replies sharing the same read buffer.
const FINAL_READ_FRAMES: usize = 4096;
pub(super) const WRITE_LIMIT: Duration = Duration::from_secs(30);
// A fresh upgrade or valid reply is sufficient for a burst of tools. Only
// an idle native device needs an extra round trip before a new dispatch.
const PROBE_IDLE: Duration = Duration::from_secs(5);
const PROBE_LIMIT: Duration = Duration::from_secs(8);

pub(super) async fn write_frames<W: AsyncWrite + Unpin>(
    mut writer: W,
    outgoing: mpsc::UnboundedReceiver<Frame>,
    wire: Wire,
) -> Result<()> {
    write_stream(&mut writer, outgoing, wire, &mut true, None).await
}

async fn write_stream<W: AsyncWrite + Unpin>(
    writer: &mut W,
    mut outgoing: mpsc::UnboundedReceiver<Frame>,
    mut wire: Wire,
    boundary: &mut bool,
    released: Option<&CancellationToken>,
) -> Result<()> {
    let mut bytes = Vec::with_capacity(256);
    while let Some(frame) = outgoing.recv().await {
        if released.is_some_and(CancellationToken::is_cancelled) {
            break;
        }
        wire.encode(&frame, &mut bytes)?;
        // Only the first, unbound stdio probe can enqueue this ACK. It must
        // be sent as JSON, ahead of any negotiated replies on this FIFO.
        if matches!(
            frame,
            Frame::EnvInfo {
                wire_form_v1_ack: true,
                ..
            }
        ) {
            wire = Wire::FormV1;
        }
        drop(frame);
        *boundary = false;
        timeout(WRITE_LIMIT, async {
            writer.write_all(&bytes).await?;
            writer.flush().await
        })
        .await
        .context("worker frame write deadline")??;
        *boundary = true;
        // Keep a reusable buffer for the hot path, not the last large image.
        if bytes.capacity() > 64 * 1024 {
            bytes = Vec::new();
        }
    }
    Ok(())
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Kind {
    Tool,
    Receipt,
    Probe,
    Ping,
    Resources,
    Hook,
    Inference,
    InferenceJob,
}

impl Kind {
    fn diagnostic(self) -> bool {
        matches!(self, Self::Ping | Self::Resources)
    }
}

impl Frame {
    fn request(&self) -> Option<(u64, Kind)> {
        match *self {
            Self::Call { id, .. } => Some((id, Kind::Tool)),
            Self::ReceiptLookup { id, .. } => Some((id, Kind::Receipt)),
            Self::ProbeEnv { id, .. } => Some((id, Kind::Probe)),
            Self::EnvPing { id } => Some((id, Kind::Ping)),
            Self::EnvResources { id, .. } => Some((id, Kind::Resources)),
            Self::RunHook { id, .. } => Some((id, Kind::Hook)),
            Self::Infer {
                id,
                callback_v1: Some(mode),
                ..
            } if mode.job_v1 => Some((id, Kind::InferenceJob)),
            Self::InferResume { id, .. } => Some((id, Kind::InferenceJob)),
            Self::Infer { id, .. } => Some((id, Kind::Inference)),
            _ => None,
        }
    }
    pub(super) fn request_id(&self) -> Option<u64> {
        self.request().map(|(id, _)| id)
    }

    fn reply(&self) -> Result<(u64, Kind, bool)> {
        Ok(match *self {
            Self::Result { id, .. } => (id, Kind::Tool, true),
            Self::ReceiptMiss { id } => (id, Kind::Receipt, true),
            Self::OutputChunk { id, .. } | Self::HandoffRequest { id } => (id, Kind::Tool, false),
            Self::EnvInfo { id, .. } => (id, Kind::Probe, true),
            Self::EnvPong { id } => (id, Kind::Ping, true),
            Self::EnvResourcesInfo { id, .. } => (id, Kind::Resources, true),
            Self::HookResult { id, .. } => (id, Kind::Hook, true),
            Self::InferEvent { id, .. } | Self::InferCallback { id, .. } => {
                (id, Kind::Inference, false)
            }
            Self::InferEnd { id, .. } => (id, Kind::Inference, true),
            Self::InferPart { id, ref part, .. } => (
                id,
                Kind::InferenceJob,
                matches!(part, inference_jobs::Part::End { .. }),
            ),
            Self::InferGone { id } => (id, Kind::InferenceJob, true),
            _ => anyhow::bail!("unexpected worker request on response channel"),
        })
    }
}

struct Slot {
    kind: Kind,
    // Terminal delivery, cancellation and disconnect all retire the ticket
    // here, even if a background task hasn't polled its queued receipt yet.
    github: Option<jcode_serverless::gateway::GitHubCommand>,
    replies: mpsc::UnboundedSender<Frame>,
    closed: CancellationToken,
}
impl Drop for Slot {
    fn drop(&mut self) {
        self.closed.cancel();
    }
}

#[derive(Default)]
struct Pending {
    active: HashMap<u64, Slot>,
    last_response: Option<tokio::time::Instant>,
    // Idle time begins on *completion*, including cancellation, not submission.
    idle_since: Option<tokio::time::Instant>,
    // A cancellation can race with already queued frames. Only these IDs are
    // allowed to produce a late reply. IDs are never reused on a connection.
    cancelled: HashSet<u64>,
}

impl Pending {
    // Reporting status must not keep a guest alive, block its release, or
    // postpone retirement of a draining connection.
    fn busy(&self) -> bool {
        self.active.values().any(|slot| !slot.kind.diagnostic())
    }
}

pub(super) struct Client {
    pub(super) announced_name: Option<String>,
    pub(super) client_env: Option<String>,
    pub(super) frames: mpsc::UnboundedSender<Frame>,
    pub(super) alive: Arc<AtomicBool>,
    pub(super) guest: std::sync::OnceLock<sandbox::Guest>,
    pub(super) link: status::Link,
    probe_gate: std::sync::OnceLock<tokio::sync::Mutex<()>>,
    terminal_bash: std::sync::OnceLock<()>,
    pending: StdMutex<Pending>,
    released: CancellationToken,
    device_revoke: Arc<AtomicBool>,
    pub(super) inference_link: std::sync::OnceLock<uuid::Uuid>,
    pub(super) link_lost: AtomicBool,
}

pub(super) struct Request {
    pub(super) id: u64,
    // From the submitted call, never inferred from untrusted reply text.
    pub(super) bash: bool,
    pub(super) terminal_ms: Option<u64>,
    // Replacing the dispatch slot must not drop the issuing socket while a
    // returned stream still owns a request. The I/O pump holds only a Weak.
    pub(super) client: Arc<Client>,
    pub(super) closed: CancellationToken,
    pub(super) activity: Option<jcode_serverless::gateway::ExecutionWork>,
    pub(super) return_path: Option<mobile_device::ReturnPath>,
    replies: mpsc::UnboundedReceiver<Frame>,
}

impl Client {
    pub(super) fn configure(self: &Arc<Self>, caps: jcode_serverless::gateway::WorkerCapabilities) {
        if let Some(link) = caps.inference_link.filter(|_| caps.inference_pin.is_some()) {
            if self.inference_link.get_or_init(|| link) != &link {
                self.revoke();
                return;
            }
        }
        if caps.probe {
            self.lock().last_response = Some(tokio::time::Instant::now());
            self.probe_gate.get_or_init(Default::default);
        }
        if caps.bash_terminal {
            self.terminal_bash.get_or_init(Default::default);
        }
        if caps.status {
            self.enable_status();
        }
    }

    pub(super) fn invalidate_probe(&self) {
        if self.probe_gate.get().is_some() {
            self.lock().last_response = None;
        }
    }

    pub(super) fn online(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.frames.is_closed()
    }

    /// Probe only the exact negotiated reverse connection, never its current
    /// replacement, a command worker, a guest, or a device share. Concurrent
    /// batch calls share the first probe's result. No Call has been queued yet.
    pub(super) async fn reachable(self: &Arc<Self>) -> bool {
        let Some(gate) = self.probe_gate.get() else {
            return self.online();
        };
        let _probe = gate.lock().await;
        if !self.online() {
            return false;
        }
        if self
            .lock()
            .last_response
            .is_some_and(|t| t.elapsed() < PROBE_IDLE)
        {
            return true;
        }
        let started = tokio::time::Instant::now();
        let Ok(mut request) = self.submit(Frame::ProbeEnv {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            working_dir: None,
            health_only: true,
            wire_form_v1: false,
        }) else {
            return false;
        };
        let result = request.recv(PROBE_LIMIT).await;
        self.link
            .record(started, matches!(result, Ok(Frame::EnvInfo { .. })));
        drop(request);
        if matches!(result, Ok(Frame::EnvInfo { .. })) {
            return self.online();
        }
        let pending = self.lock();
        if pending.last_response.is_none_or(|t| t < started) {
            // Reject further submissions, but let earlier dispatched calls
            // drain on their original socket, even if a new worker attaches.
            self.alive.store(false, Ordering::Release);
            self.finish_draining(&pending);
            ENV_CHANGED.notify_waiters();
        }
        false
    }

    fn finish_draining(&self, pending: &Pending) {
        if !self.alive.load(Ordering::Acquire) && !pending.busy() {
            self.released.cancel();
        }
    }

    pub(super) fn activity_target(&self) -> Option<jcode_serverless::gateway::ExecutionTarget> {
        use jcode_serverless::gateway::ExecutionTarget;
        Some(match self.guest.get() {
            Some(guest) => ExecutionTarget::Sandbox(guest.id),
            None => ExecutionTarget::Device(self.announced_name.clone()?),
        })
    }

    pub(super) fn observe(
        &self,
        session: &str,
        busy: bool,
    ) -> Option<jcode_serverless::gateway::ExecutionWork> {
        use jcode_serverless::gateway::EnvironmentActivity;
        let target = self.activity_target()?;
        // A binding can end after submission. Only attribute activity to
        // the parent while the binding is still present.
        let parent = if session.starts_with(SWARM_CHILD_PREFIX) {
            bound_swarm_target(session)
        } else {
            None
        };
        let scope = parent.as_ref().map_or(session, |p| p.parent.as_str());
        EnvironmentActivity::observe(scope, target, &self.alive, busy)
    }

    pub(super) fn touch(&self) -> bool {
        let mut pending = self.lock();
        pending.idle_since = Some(tokio::time::Instant::now());
        self.online()
    }

    /// A release cannot race a new submit or abort a tool that still owns a reply.
    pub(super) fn release_if_idle(&self) -> Result<()> {
        let pending = self.lock();
        anyhow::ensure!(
            !pending.busy(),
            "Sandbox is busy. Wait for running tools before releasing it."
        );
        self.alive.store(false, Ordering::Release);
        self.released.cancel();
        Ok(())
    }

    /// Serialize retirement with submit. A foreground, adopted background or
    /// child-agent request always owns its connection through its last reply.
    pub(super) async fn retire_after_idle(&self, grace: Duration) {
        loop {
            let delay = {
                let mut pending = self.lock();
                let since = *pending
                    .idle_since
                    .get_or_insert_with(tokio::time::Instant::now);
                if pending.busy() {
                    grace
                } else if let Some(remaining) =
                    grace.checked_sub(since.elapsed()).filter(|d| !d.is_zero())
                {
                    remaining
                } else {
                    self.alive.store(false, Ordering::Release);
                    // A status reader may still hold an Arc. End the channel at
                    // its original deadline, not when that reader finishes.
                    self.released.cancel();
                    return;
                }
            };
            tokio::select! {
                _ = self.released.cancelled() => return,
                _ = tokio::time::sleep(delay) => {},
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn submit(self: &Arc<Self>, frame: Frame) -> Result<Request> {
        self.submit_with_ticket(frame, None)
    }

    pub(super) fn submit_with_ticket(
        self: &Arc<Self>,
        mut frame: Frame,
        github: Option<jcode_serverless::gateway::GitHubCommand>,
    ) -> Result<Request> {
        let (id, kind) = frame.request().context("not a worker request")?;
        let bash = matches!(&frame, Frame::Call { name, .. } if name == "bash");
        // Negotiate only with the exact client accepting this Call. Never
        // infer support from another socket or fields inside model input.
        let terminal_ms = match &mut frame {
            Frame::Call {
                bash_terminal_v1,
                input,
                ..
            } => {
                let supported = self.terminal_bash.get().is_some();
                if bash && bash_terminal_v1.is_some() {
                    // Only an explicit background timeout is a hard request.
                    // Foreground waits and omitted limits may still downgrade.
                    if !supported
                        && input["run_in_background"] == true
                        && let Some(ms) = input["timeout"].as_u64()
                    {
                        anyhow::ensure!(
                            ms <= BACKGROUND_COMMAND_TIMEOUT_MS,
                            "Bash not dispatched: this worker cannot return a final result for a background timeout of {ms} ms (legacy limit: {BACKGROUND_COMMAND_TIMEOUT_MS} ms). Update and reconnect the worker for longer jobs, or request at most {BACKGROUND_COMMAND_TIMEOUT_MS} ms for a shorter job."
                        );
                    }
                    if !supported {
                        legacy_bash::silence_device_delivery(input)?;
                    }
                    worker_foreground(input);
                }
                if !bash || !supported {
                    *bash_terminal_v1 = None;
                }
                *bash_terminal_v1
            }
            _ => None,
        };
        let mut pending = self.lock();
        anyhow::ensure!(
            self.alive.load(Ordering::Acquire),
            "execution worker disconnected before dispatch"
        );
        anyhow::ensure!(
            id != 0 && !pending.active.contains_key(&id) && !pending.cancelled.contains(&id),
            "duplicate worker request"
        );
        let (replies, rx) = mpsc::unbounded_channel();
        let closed = CancellationToken::new();
        self.frames
            .send(frame)
            .map_err(|_| anyhow::anyhow!("execution worker disconnected before dispatch"))?;
        pending.active.insert(
            id,
            Slot {
                kind,
                github,
                replies,
                closed: closed.clone(),
            },
        );
        Ok(Request {
            return_path: None,
            activity: None,
            bash,
            terminal_ms,
            id,
            client: Arc::clone(self),
            closed,
            replies: rx,
        })
    }

    fn deliver(&self, frame: Frame) -> Result<()> {
        let (id, kind, terminal) = frame.reply()?;
        let mut pending = self.lock();
        if pending.cancelled.contains(&id) {
            if terminal {
                pending.cancelled.remove(&id);
            }
            return Ok(());
        }
        let slot = pending
            .active
            .get_mut(&id)
            .context("unknown worker reply ID")?;
        anyhow::ensure!(
            kind == slot.kind
                || (slot.kind == Kind::Receipt && matches!(frame, Frame::Result { .. })),
            "worker reply kind mismatch"
        );
        if terminal && self.guest.get().is_some() {
            drop(slot.github.take());
        }
        if let Frame::OutputChunk { data, .. } = frame {
            crate::logging::debug(&format!(
                "Execution worker chunk call={id} bytes={}",
                data.len()
            ));
        } else if slot.replies.send(frame).is_err() {
            anyhow::bail!("worker reply receiver closed");
        }
        if !kind.diagnostic() && self.probe_gate.get().is_some() {
            pending.last_response = Some(tokio::time::Instant::now());
        }
        if terminal {
            pending.active.remove(&id);
            if !kind.diagnostic() {
                pending.idle_since = Some(tokio::time::Instant::now());
            }
            self.finish_draining(&pending);
        }
        Ok(())
    }

    pub(super) fn enable_device_revoke(&self) {
        self.device_revoke.store(true, Ordering::Release);
    }

    /// Revoke a shared connection (including pending requests) when its authorization expires.
    pub(super) fn revoke(&self) {
        self.disconnect();
        self.released.cancel();
    }

    /// No new submissions or native callbacks can use a failed return path.
    /// Keep the reply queues until the final nonblocking read has completed.
    fn stop_writing(&self) {
        let mut pending = self.lock();
        self.alive.store(false, Ordering::Release);
        for slot in pending.active.values_mut() {
            drop(slot.github.take());
            slot.closed.cancel();
        }
    }

    fn disconnect(&self) {
        let mut pending = self.lock();
        self.alive.store(false, Ordering::Release);
        pending.active.clear();
        pending.cancelled.clear();
        ENV_CHANGED.notify_waiters();
    }

    #[cfg(test)]
    pub(super) fn pending_count(&self) -> usize {
        self.lock().active.len()
    }
}

impl Request {
    pub(super) fn send_receipt(
        &self,
        request_id: String,
        content: String,
        is_error: bool,
    ) -> Result<()> {
        let client = &self.client;
        let pending = client.lock();
        anyhow::ensure!(
            pending
                .active
                .get(&self.id)
                .is_some_and(|slot| slot.kind == Kind::Inference),
            "inference no longer active"
        );
        client
            .frames
            .send(Frame::InferReceipt {
                id: self.id,
                request_id,
                content,
                is_error,
            })
            .map_err(|_| anyhow::anyhow!("inference worker disconnected"))
    }
    /// Only the original tool waiter may ask for a receipt. Never extend
    /// its deadline, start another Call, or recurse if the lookup link dies.
    pub(super) async fn recv_tool(&mut self, limit: Duration) -> Result<Frame> {
        let deadline = tokio::time::Instant::now() + limit;
        let result = self.recv(limit).await;
        if result.is_err()
            && self.client.link_lost.load(Ordering::Acquire)
            && let Some(path) = self.return_path.take()
        {
            if deadline > tokio::time::Instant::now()
                && let Ok(Some(frame)) =
                    tokio::time::timeout_at(deadline, Box::pin(path.lookup(self.id))).await
            {
                return Ok(frame);
            }
        }
        result
    }

    pub(super) async fn recv(&mut self, limit: Duration) -> Result<Frame> {
        let mut frame = timeout(limit, self.replies.recv())
            .await
            .context("worker reply deadline expired")?
            .context("execution worker disconnected")?;
        if self.client.guest.get().is_some() {
            frame.redact_git_tickets();
        }
        Ok(frame)
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        let client = &self.client;
        let mut pending = client.lock();
        if let Some(slot) = pending.active.remove(&self.id) {
            if !slot.kind.diagnostic() {
                pending.idle_since = Some(tokio::time::Instant::now());
            }
            pending.cancelled.insert(self.id);
            if client.frames.send(Frame::Cancel { id: self.id }).is_err() {
                crate::logging::debug("Worker already disconnected during cancellation");
            }
            client.finish_draining(&pending);
        }
    }
}

pub(super) fn spawn_client_io<R, W>(
    mut reader: BufReader<R>,
    mut writer: W,
    child: Option<tokio::process::Child>,
    announced_name: Option<String>,
    client_env: Option<String>,
    wire: Wire,
) -> (Arc<Client>, oneshot::Receiver<()>)
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (frames, outgoing) = mpsc::unbounded_channel();
    let client = Arc::new(Client {
        announced_name,
        client_env,
        frames,
        alive: Arc::new(AtomicBool::new(true)),
        guest: Default::default(),
        link: status::Link::new(),
        probe_gate: Default::default(),
        terminal_bash: Default::default(),
        pending: StdMutex::default(),
        released: CancellationToken::new(),
        device_revoke: Arc::default(),
        inference_link: Default::default(),
        link_lost: AtomicBool::new(false),
    });
    let weak = Arc::downgrade(&client);
    let released = client.released.clone();
    let device_revoke = client.device_revoke.clone();
    let (eof, disconnected) = oneshot::channel();
    tokio::spawn(async move {
        let _child = child;
        let read = async {
            let mut trailing = 0;
            while let Some(frame) = wire.read(&mut reader).await? {
                let Some(client) = weak.upgrade() else {
                    break;
                };
                client.deliver(frame)?;
                if client.frames.is_closed() {
                    trailing += 1;
                    if trailing == FINAL_READ_FRAMES || released.is_cancelled() {
                        break;
                    }
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::pin!(read);
        // Losing either half must wake *all* waiters, even if the peer keeps
        // the other half open. Never detach a stuck writer or a child process.
        let mut protocol_error = false;
        let mut boundary = true;
        let result = tokio::select! {
            result = &mut read => result,
            result = write_stream(&mut writer, outgoing, wire, &mut boundary, Some(&released)) => {
                if result.is_err() && !released.is_cancelled()
                    && let Some(client) = weak.upgrade()
                {
                    client.stop_writing();
                    // An earlier receipt can be fully readable but yield partway
                    // through decoding when Tokio runs out of cooperative budget.
                    // Renew only that budget. Stop at an ordinary Pending, EOF,
                    // protocol error or release. Never wait for input or resend.
                    for poll in 0..FINAL_READ_POLLS {
                        if poll != 0 {
                            tokio::task::yield_now().await;
                        }
                        if released.is_cancelled() {
                            break;
                        }
                        if let Some(final_read) = read.as_mut().now_or_never() {
                            // A broken writer must not mask a buffered bad reply.
                            protocol_error = final_read.as_ref().is_err_and(|e| !link_error(e));
                            break;
                        }
                        if tokio::task::coop::has_budget_remaining() {
                            break;
                        }
                    }
                }
                result
            },
            _ = released.cancelled() => Ok(()),
        };
        let lost = !released.is_cancelled()
            && !protocol_error
            && result.as_ref().err().is_none_or(link_error);
        if let Some(client) = weak.upgrade() {
            // EOF or an I/O loss, not a protocol violation or revocation.
            // Publish before disconnect drops the outstanding reply senders.
            if lost {
                client.link_lost.store(true, Ordering::Release);
            }
            client.disconnect();
        }
        // Best effort only: do not flush queued calls after revocation or
        // append a frame to a partial write. The worker independently enforces
        // its local grant and orphan deadline if the link is already broken.
        if !lost && boundary && device_revoke.load(Ordering::Acquire) {
            let mut bytes = Vec::new();
            if wire.encode(&Frame::DeviceRevoke, &mut bytes).is_err()
                || !matches!(
                    timeout(Duration::from_millis(250), async {
                        writer.write_all(&bytes).await?;
                        writer.flush().await
                    })
                    .await,
                    Ok(Ok(()))
                )
            {
                crate::logging::debug(
                    "Device revoke could not be delivered before closing the link",
                );
            }
        }
        if let Err(error) = result {
            crate::logging::warn(&format!("Closing worker connection: {error}"));
        }
        drop(eof);
    });
    (client, disconnected)
}

pub(super) fn link_error(error: &anyhow::Error) -> bool {
    error.is::<tokio::time::error::Elapsed>()
        || error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() != std::io::ErrorKind::InvalidData)
}
