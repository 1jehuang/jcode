//! Connectivity holds are independent of provider backoffs and rate limits.
use super::{App, ProcessingStatus};
use std::time::{Duration, Instant};

/// Keep the same listener and in-flight probe across unrelated select wakes.
/// Cancelling or replacing the hold drops the future, including its monitor.
pub(in crate::tui::app) fn sync_held_network_wait<F: Future<Output = bool>>(
    active: &mut Option<(Instant, std::pin::Pin<Box<F>>)>,
    deadline: Option<Instant>,
    start: impl FnOnce(Instant) -> F,
) {
    if active.as_ref().map(|(at, _)| *at) != deadline {
        *active = deadline.map(|at| (at, Box::pin(start(at))));
    }
}

pub(in crate::tui::app) async fn wait_for_held_network(deadline: Instant) -> bool {
    let mut changes = crate::network_retry::NetworkChanges::new();
    wait_for_held_network_with(
        deadline,
        async |delay| changes.wait(delay).await,
        crate::network_retry::is_probably_online,
    )
    .await
}

pub(in crate::tui::app) async fn wait_for_held_network_with(
    deadline: Instant,
    mut wait: impl AsyncFnMut(Duration) -> bool,
    mut probe: impl AsyncFnMut() -> bool,
) -> bool {
    loop {
        // A provider-only failure still gets the full backoff without a hint.
        let remaining = deadline.saturating_duration_since(Instant::now());
        let changed = !remaining.is_zero() && wait(remaining).await;
        let online = probe().await;
        if online || !changed || Instant::now() >= deadline {
            return online;
        }
        // Link-up can precede DNS. Keep listening against the original deadline.
    }
}

impl App {
    pub(in crate::tui::app) fn schedule_pending_remote_retry(&mut self, reason: &str) -> bool {
        // A transport backoff can supersede an existing connectivity hold.
        // It also owns both retry timestamps but must never wake on a hint.
        if self.held_network_deadline().is_some() {
            self.status = ProcessingStatus::Idle;
            self.status_detail = None;
        }
        // The configured limit caps the hard-coded baseline: a higher
        // configured budget must take effect, a lower one must not be blown
        // through by this default. The with_limit helper applies the same min.
        self.schedule_pending_remote_retry_with_limit(reason, Self::AUTO_RETRY_MAX_ATTEMPTS)
    }

    pub(in crate::tui::app) fn schedule_pending_remote_network_wait(
        &mut self,
        reason: &str,
    ) -> bool {
        self.schedule_pending_remote_network_wait_with_force(reason, false)
    }

    /// The server can report WaitingForNetwork for its own active request.
    /// Only a locally held turn owns both halves of this retry deadline.
    pub(in crate::tui::app) fn held_network_deadline(&self) -> Option<Instant> {
        let deadline = self.rate_limit_reset?;
        let pending = self.rate_limit_pending_message.as_ref()?;
        (!self.is_processing
            && matches!(self.status, ProcessingStatus::WaitingForNetwork { .. })
            && pending.auto_retry
            && pending.retry_at == Some(deadline))
        .then_some(deadline)
    }

    /// A probe may finish after a cancellation, a new turn or a different
    /// backoff. Only release the exact hold that requested it, never send here.
    pub(in crate::tui::app) fn finish_held_network_wait(
        &mut self,
        deadline: Instant,
        online: bool,
    ) -> bool {
        if self.held_network_deadline() != Some(deadline) {
            return false;
        }
        if !online {
            self.schedule_pending_remote_network_wait("network probe still failing");
            return false;
        }
        let now = Instant::now();
        self.rate_limit_reset = Some(now);
        if let Some(pending) = self.rate_limit_pending_message.as_mut() {
            pending.retry_at = Some(now);
        }
        self.status = ProcessingStatus::Idle;
        self.status_detail = None;
        true
    }
}
