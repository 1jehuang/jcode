//! Purpose: Bound ACP control replies and preserve unrelated daemon events.
//! Invariants: Deferred events survive cancellation and prompt admission is released on every exit.
//! Outbound module/file tree:
//! src/cli/acp/control.rs
//! ├── external: anyhow [runtime]
//! ├── external: std [runtime]
//! ├── external: tokio [runtime]
//! └── src/cli/acp.rs
//! Inbound consuming file tree:
//! src/cli/acp/control.rs
//! ├── src/cli/acp/control_dispatch_tests.rs
//! ├── src/cli/acp/control_edge_tests.rs
//! ├── src/cli/acp/control_routes.rs
//! ├── src/cli/acp/control_tests.rs
//! └── src/cli/acp/session_wire.rs
use super::*;
use std::collections::VecDeque;
use std::time::Duration;

pub(super) const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);

/// Own the deferred events while a control waits. Drop restores them even if
/// its future is cancelled, errors or reaches its deadline.
struct Deferred<'a> {
    session: &'a DaemonSession,
    events: VecDeque<ServerEvent>,
}
impl Drop for Deferred<'_> {
    fn drop(&mut self) {
        let mut queue = self
            .session
            .deferred
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.events.append(&mut queue);
        *queue = std::mem::take(&mut self.events);
    }
}

pub(super) async fn wait(
    session: &DaemonSession,
    id: u64,
    accept: impl Fn(&ServerEvent) -> bool,
) -> Result<ServerEvent> {
    let deadline = tokio::time::Instant::now() + session.control_timeout;
    let mut deferred = Deferred {
        session,
        events: VecDeque::new(),
    };
    tokio::time::timeout_at(deadline, async {
        // Only one control may own wire reads. Prompt and config routes are
        // excluded by the session's prompt_running reservation.
        let _owner = session.control_owner.lock().await;
        loop {
            let notified = session.cancel_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if session.cancel_requested.load(Ordering::SeqCst) {
                anyhow::bail!("ACP control request cancelled; execution outcome may be unknown");
            }
            let event = tokio::select! {
                biased;
                _ = &mut notified => anyhow::bail!("ACP control request cancelled; execution outcome may be unknown"),
                event = session.read_event() => event?,
            };
            match &event {
                ServerEvent::Error { id: reply, message, .. } if *reply == id => anyhow::bail!(message.clone()),
                ServerEvent::Ack { id: reply } if *reply == id => continue,
                _ => {}
            }
            if accept(&event) { return Ok(event); }
            deferred.events.push_back(event);
        }
    }).await.with_context(|| format!("ACP control request {id} timed out; execution outcome may be unknown"))?
}

/// All prompt exits, including a broken ACP output stream, release admission.
/// Synchronous state makes this guard cancellation-safe without spawning work.
pub(super) struct PromptGuard(pub(super) Arc<DaemonSession>);
impl Drop for PromptGuard {
    fn drop(&mut self) {
        *self
            .0
            .active_prompt_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.0.cancel_requested.store(false, Ordering::SeqCst);
        self.0.prompt_queued.store(false, Ordering::SeqCst);
        self.0.prompt_running.store(false, Ordering::SeqCst);
        self.0.reader_handoff.notify_waiters();
    }
}
