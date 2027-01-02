use super::*;
use input::prepend_queued_payload;

/// How long queue dispatch waits for the server's by-id cancel answer before
/// falling back to a clear-all request, whose Ack must precede replay.
const SOFT_INTERRUPT_RECOVERY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub(in crate::tui::app) enum SoftInterruptRecovery {
    ById(u64, Instant),
    ClearAll(u64, Instant, usize),
    RetryClear(Instant),
}

impl SoftInterruptRecovery {
    pub(in crate::tui::app) fn request_id(self) -> Option<u64> {
        match self {
            Self::ById(id, _) | Self::ClearAll(id, _, _) => Some(id),
            Self::RetryClear(_) => None,
        }
    }

    fn started(self) -> Instant {
        match self {
            Self::ById(_, started) | Self::ClearAll(_, started, _) | Self::RetryClear(started) => {
                started
            }
        }
    }
}

impl App {
    pub(in crate::tui::app) fn track_pending_soft_interrupt(
        &mut self,
        request_id: u64,
        content: String,
    ) {
        self.track_pending_soft_interrupt_with_images(request_id, content, Vec::new());
    }

    pub(in crate::tui::app) fn track_pending_soft_interrupt_with_images(
        &mut self,
        request_id: u64,
        content: String,
        images: Vec<(String, String)>,
    ) {
        let content_bytes = content.len();
        let content_chars = content.chars().count();
        if self.pending_soft_interrupts.is_empty() {
            self.sent_soft_interrupts.clear();
            if let Some(SoftInterruptRecovery::ClearAll(_, _, covered)) =
                &mut self.soft_interrupt_recovery
            {
                *covered = 0;
            }
            self.pending_soft_interrupt_images.clear();
        }
        if !images.is_empty() {
            self.pending_soft_interrupt_images
                .push((request_id, images));
        }
        self.sent_soft_interrupts
            .push((request_id, content.clone()));
        self.pending_soft_interrupt_requests
            .push((request_id, content.clone()));
        self.pending_soft_interrupts.push(content);
        crate::logging::info(&format!(
            "REMOTE_SOFT_INTERRUPT_TRACK_PENDING id={} content_bytes={} content_chars={} pending_requests={} pending_messages={}",
            request_id,
            content_bytes,
            content_chars,
            self.pending_soft_interrupt_requests.len(),
            self.pending_soft_interrupts.len()
        ));
    }

    pub(super) fn acknowledge_pending_soft_interrupt(&mut self, request_id: u64) -> bool {
        if let Some(SoftInterruptRecovery::ClearAll(id, _, covered)) = self.soft_interrupt_recovery
            && id == request_id
        {
            let mut recovered = Vec::new();
            for _ in 0..covered.min(self.pending_soft_interrupts.len()) {
                recovered.push(self.remove_pending_soft_interrupt(0));
            }
            self.soft_interrupt_recovery = None;
            for (content, images) in recovered.into_iter().rev() {
                prepend_queued_payload(self, content, images);
            }
            self.set_status_notice("Recovered queued interleave after turn finished");
            return true;
        }
        if let Some(index) = self
            .pending_soft_interrupt_requests
            .iter()
            .position(|(id, _)| *id == request_id)
        {
            self.pending_soft_interrupt_requests.remove(index);
            crate::logging::info(&format!(
                "REMOTE_SOFT_INTERRUPT_ACK_MATCHED id={} pending_requests={} pending_messages={}",
                request_id,
                self.pending_soft_interrupt_requests.len(),
                self.pending_soft_interrupts.len()
            ));
            true
        } else {
            if !self.pending_soft_interrupt_requests.is_empty() {
                crate::logging::info(&format!(
                    "REMOTE_SOFT_INTERRUPT_ACK_UNMATCHED id={} pending_requests={} pending_messages={}",
                    request_id,
                    self.pending_soft_interrupt_requests.len(),
                    self.pending_soft_interrupts.len()
                ));
            }
            false
        }
    }

    pub(in crate::tui::app) fn clear_pending_soft_interrupt_tracking(&mut self) {
        crate::logging::info(&format!(
            "REMOTE_SOFT_INTERRUPT_TRACKING_CLEAR pending_requests={} pending_messages={}",
            self.pending_soft_interrupt_requests.len(),
            self.pending_soft_interrupts.len()
        ));
        self.pending_soft_interrupts.clear();
        self.pending_soft_interrupt_images.clear();
        self.pending_soft_interrupt_requests.clear();
        self.sent_soft_interrupts.clear();
        self.soft_interrupt_recovery = None;
    }

    /// Remove one pending interrupt with its tracking and request-keyed images.
    fn remove_pending_soft_interrupt(&mut self, index: usize) -> (String, Vec<(String, String)>) {
        // Reloaded messages have no IDs and precede the tracked suffix.
        let unnamed = self
            .pending_soft_interrupts
            .len()
            .saturating_sub(self.sent_soft_interrupts.len());
        // Reloaded text-only interrupts have no request ID. Never borrow
        // attachments from a later request with the same prompt.
        let mut images = Vec::new();
        if index >= unnamed {
            let (request_id, _) = self.sent_soft_interrupts.remove(index - unnamed);
            self.pending_soft_interrupt_requests
                .retain(|(id, _)| *id != request_id);
            images = self.take_pending_soft_interrupt_images(request_id);
        }
        if let Some(SoftInterruptRecovery::ClearAll(_, _, covered)) =
            &mut self.soft_interrupt_recovery
            && index < *covered
        {
            *covered -= 1;
        }
        (self.pending_soft_interrupts.remove(index), images)
    }

    fn take_sent_soft_interrupt(&mut self, content: &str) -> Vec<(String, String)> {
        let request_id = self
            .sent_soft_interrupts
            .iter()
            .position(|(_, sent)| sent == content)
            .map(|index| self.sent_soft_interrupts.remove(index).0);
        if let Some(index) =
            self.pending_soft_interrupt_requests
                .iter()
                .position(|(id, pending)| {
                    request_id.map_or_else(|| pending == content, |request| request == *id)
                })
        {
            self.pending_soft_interrupt_requests.remove(index);
        }
        match request_id {
            Some(id) => self.take_pending_soft_interrupt_images(id),
            // Reloaded text-only interrupts have no request ID. Never borrow
            // attachments from a later request with the same prompt.
            None => Vec::new(),
        }
    }

    /// Server caller ids for every pending soft interrupt, or `None` when any
    /// of them cannot be named (restored from a reload snapshot, for example).
    fn pending_soft_interrupt_client_ids(&self) -> Option<Vec<String>> {
        let mut used = vec![false; self.sent_soft_interrupts.len()];
        let mut ids = Vec::with_capacity(self.pending_soft_interrupts.len());
        for pending in &self.pending_soft_interrupts {
            let index = self
                .sent_soft_interrupts
                .iter()
                .enumerate()
                .position(|(index, (_, sent))| !used[index] && sent == pending)?;
            used[index] = true;
            ids.push(crate::tui::backend::soft_interrupt_client_id(
                self.sent_soft_interrupts[index].0,
            ));
        }
        Some(ids)
    }

    /// True while the server has been asked which pending soft interrupts are
    /// still queued. Queue dispatch waits for the answer: requeueing first
    /// would resend a prompt the server already started as its own turn.
    pub(super) fn soft_interrupt_recovery_in_flight(&self) -> bool {
        self.soft_interrupt_recovery
            .is_some_and(|recovery| recovery.started().elapsed() < SOFT_INTERRUPT_RECOVERY_TIMEOUT)
    }

    pub(super) fn fail_soft_interrupt_recovery(&mut self, id: u64, message: &str) -> bool {
        if self
            .soft_interrupt_recovery
            .and_then(SoftInterruptRecovery::request_id)
            != Some(id)
        {
            return false;
        }
        // Invalidate the failed id so a late Ack cannot authorize replay.
        self.soft_interrupt_recovery = Some(SoftInterruptRecovery::RetryClear(Instant::now()));
        self.push_display_message(DisplayMessage::error(format!(
            "Queued interleave retained; server cancellation failed: {message}"
        )));
        self.set_status_notice("Queued interleave recovery failed");
        true
    }

    /// Apply the server's verdict on a by-id recovery cancel. Only interrupts
    /// the server still had queued are safe to retry remotely. The local-only
    /// path may also requeue an input that nobody acknowledged.
    pub(super) fn finish_soft_interrupt_recovery(
        &mut self,
        id: u64,
        cancelled: &[String],
        not_queued: &[String],
    ) -> bool {
        if !matches!(self.soft_interrupt_recovery, Some(SoftInterruptRecovery::ById(request, _)) if request == id)
        {
            return false;
        }
        self.soft_interrupt_recovery = None;
        let mut recovered = Vec::new();
        let mut accepted = 0usize;
        // Server verdicts are grouped by outcome, not submission order. Both
        // groups can contain recoverable prompts when an unacknowledged send
        // never reached the server. Preserve send order so corrections cannot
        // overtake the prompts they correct.
        let verdicts: Vec<_> = self
            .sent_soft_interrupts
            .iter()
            .filter_map(|(request, _)| {
                let client_id = crate::tui::backend::soft_interrupt_client_id(*request);
                if cancelled.contains(&client_id) {
                    Some((client_id, true))
                } else if not_queued.contains(&client_id) {
                    Some((client_id, false))
                } else {
                    None
                }
            })
            .collect();
        for (client_id, was_queued) in verdicts {
            let Some(index) = self.sent_soft_interrupts.iter().position(|(request, _)| {
                crate::tui::backend::soft_interrupt_client_id(*request) == client_id
            }) else {
                continue;
            };
            let (request_id, content) = self.sent_soft_interrupts.remove(index);
            let unacked = self
                .pending_soft_interrupt_requests
                .iter()
                .position(|(request, _)| *request == request_id)
                .map(|index| self.pending_soft_interrupt_requests.remove(index))
                .is_some();
            let Some(pending) = self
                .pending_soft_interrupts
                .iter()
                .position(|pending| pending == &content)
            else {
                continue;
            };
            self.pending_soft_interrupts.remove(pending);
            let images = self.take_pending_soft_interrupt_images(request_id);
            if !was_queued && self.hosted_input_guard() {
                // The local ACK proves neither injection nor refusal by the
                // gateway. Without a positive by-id cancellation, keep the
                // original text and media available for review only.
                self.hold_hosted_input(content, images);
            } else if was_queued || unacked {
                recovered.push((content, images));
            } else {
                accepted += 1;
            }
        }
        crate::logging::info(&format!(
            "RECOVERY_SOFT_INTERRUPT_RESULT request_id={} requeued={} already_accepted={} session_id={:?} queued={} pending_messages={}",
            id,
            recovered.len(),
            accepted,
            self.remote_session_id,
            self.queued_messages.len(),
            self.pending_soft_interrupts.len()
        ));
        if !recovered.is_empty() {
            for (content, images) in recovered.into_iter().rev() {
                prepend_queued_payload(self, content, images);
            }
            self.set_status_notice("Recovered queued interleave after turn finished");
        }
        true
    }

    pub(in crate::tui::app) fn requeue_soft_interrupts(&mut self, interrupts: Vec<String>) {
        if interrupts.is_empty() {
            return;
        }
        // Take in FIFO order before prepending: identical marker-only prompts
        // can have different payloads.
        let prompts: Vec<_> = interrupts
            .into_iter()
            .map(|text| {
                let images = self.take_sent_soft_interrupt(&text);
                (text, images)
            })
            .collect();
        self.clear_pending_soft_interrupt_tracking();
        for (text, images) in prompts.into_iter().rev() {
            prepend_queued_payload(self, text, images);
        }
    }

    fn take_pending_soft_interrupt_images(&mut self, request_id: u64) -> Vec<(String, String)> {
        if let Some(index) = self
            .pending_soft_interrupt_images
            .iter()
            .position(|(pending, _)| *pending == request_id)
        {
            self.pending_soft_interrupt_images.remove(index).1
        } else {
            Vec::new()
        }
    }

    pub(super) fn mark_soft_interrupt_injected(&mut self, content: &str) -> Vec<(String, String)> {
        crate::logging::info(&format!(
            "REMOTE_SOFT_INTERRUPT_MARK_INJECTED content_bytes={} content_chars={} pending_requests={} pending_messages={}",
            content.len(),
            content.chars().count(),
            self.pending_soft_interrupt_requests.len(),
            self.pending_soft_interrupts.len()
        ));
        if let Some(images) = self.mark_combined_soft_interrupt_injected(content) {
            return images;
        }

        let mut injected_images = Vec::new();
        if let Some(index) = self
            .pending_soft_interrupts
            .iter()
            .position(|pending| pending == content)
        {
            injected_images = self.remove_pending_soft_interrupt(index).1;
        }

        injected_images
    }

    fn mark_combined_soft_interrupt_injected(
        &mut self,
        content: &str,
    ) -> Option<Vec<(String, String)>> {
        let mut combined = String::new();
        for (index, pending) in self.pending_soft_interrupts.iter().enumerate() {
            if index > 0 {
                combined.push_str("\n\n");
            }
            combined.push_str(pending);

            if combined == content {
                let count = index + 1;
                let mut images = Vec::new();
                for _ in 0..count {
                    images.extend(self.remove_pending_soft_interrupt(0).1);
                }
                return Some(images);
            }

            if !content.starts_with(&combined) {
                break;
            }
        }

        None
    }
}

/// Recover an in-flight queued continuation back into the queue.
///
/// A queued follow-up that was already taken from `queued_messages` and handed
/// to `begin_remote_send` lives only in `rate_limit_pending_message` while it
/// is in flight. That pending shape (`is_system` with `auto_retry == false`)
/// has no retry path: the tick resend requires a rate-limit reset timestamp
/// and the disconnect resend requires `auto_retry`. If the connection dies
/// before the turn completes (typically a server reload handoff racing the
/// dispatch), clearing the pending message silently drops the user's queued
/// message (issue #391). Instead, put it back at the front of the queue so it
/// is re-sent once the turn is proven idle after reconnect, which is the
/// queue's contract.
pub(super) fn recover_undelivered_queued_continuation(app: &mut App, reason: &str) -> bool {
    recover_queued_continuation(app, reason, false)
}

/// A busy rejection proves the send was not accepted, including automatic
/// reminders. Unlike a disconnect, it is safe to queue these without risking
/// replaying a continuation that the server is already running.
pub(super) fn recover_rejected_queued_continuation(app: &mut App) -> bool {
    recover_queued_continuation(app, "server busy rejection", true)
}

fn recover_queued_continuation(app: &mut App, reason: &str, rejected: bool) -> bool {
    let is_recoverable = app
        .rate_limit_pending_message
        .as_ref()
        .is_some_and(|pending| {
            pending.is_system
                && (rejected || !pending.auto_retry)
                && (!pending.content.trim().is_empty() || pending.system_reminder.is_some())
        });
    if !is_recoverable {
        return false;
    }
    let Some(pending) = app.rate_limit_pending_message.take() else {
        return false;
    };
    app.rate_limit_reset = None;
    crate::logging::info(&format!(
        "RECOVERY_CONTINUATION_REQUEUED reason={:?} content_chars={} has_reminder={} session_id={:?} request_id={:?} queued_before={} images={}",
        reason,
        pending.content.chars().count(),
        pending.system_reminder.is_some(),
        app.remote_session_id,
        app.current_message_id,
        app.queued_messages.len(),
        pending.images.len()
    ));
    if let Some(reminder) = pending.system_reminder {
        app.hidden_queued_system_messages.insert(0, reminder);
    }
    if !pending.content.trim().is_empty() {
        prepend_queued_payload(app, pending.content, pending.images);
    }
    true
}

pub(super) fn recover_local_interleave_to_queue(app: &mut App, reason: &str) -> bool {
    let Some(interleave) = app.interleave_message.take() else {
        return false;
    };
    if interleave.trim().is_empty() {
        return false;
    }

    crate::logging::info(&format!(
        "RECOVERY_INTERLEAVE_REQUEUED reason={:?} session_id={:?} request_id={:?} content_bytes={} queued_before={}",
        reason,
        app.remote_session_id,
        app.current_message_id,
        interleave.len(),
        app.queued_messages.len()
    ));
    let images = std::mem::take(&mut app.interleave_images);
    prepend_queued_payload(app, interleave, images);
    true
}

pub(super) async fn recover_stranded_soft_interrupts(
    app: &mut App,
    remote: &mut RemoteConnection,
) -> bool {
    if app.pending_soft_interrupts.is_empty() {
        app.soft_interrupt_recovery = None;
        return false;
    }
    if app.is_processing || app.soft_interrupt_recovery_in_flight() {
        return false;
    }
    // The turn ended on this client, but the server may already have accepted
    // a pending interrupt: one that reaches an idle session starts its own
    // turn. Ask which are still queued and requeue only those. Blind requeueing
    // sent the same prompt twice and drew "Already processing a message".
    let previous_recovery = app.soft_interrupt_recovery.take();
    if let Some(recovery) = previous_recovery {
        crate::logging::info(&format!(
            "RECOVERY_SOFT_INTERRUPT_TIMEOUT session_id={:?} request_id={:?} elapsed_ms={} pending_messages={} queued={}",
            app.remote_session_id,
            recovery.request_id(),
            recovery.started().elapsed().as_millis(),
            app.pending_soft_interrupts.len(),
            app.queued_messages.len()
        ));
    }
    let client_ids = if previous_recovery.is_none() {
        app.pending_soft_interrupt_client_ids()
    } else {
        None
    };
    if client_ids.is_none() && app.hosted_input_guard() {
        // A timeout or a legacy server without request IDs cannot attest
        // that these inputs were never injected or started as their own turn.
        app.hold_hosted_sends(false);
        return false;
    }
    let requested = match client_ids {
        Some(ids) => remote
            .cancel_soft_interrupts_by_id(ids)
            .await
            .map(|id| SoftInterruptRecovery::ById(id, Instant::now())),
        None => remote.cancel_soft_interrupts().await.map(|id| {
            // Only this pending prefix was covered by the clear write.
            SoftInterruptRecovery::ClearAll(id, Instant::now(), app.pending_soft_interrupts.len())
        }),
    };
    match requested {
        Ok(recovery) => {
            crate::logging::info(&format!(
                "RECOVERY_SOFT_INTERRUPT_REQUESTED session_id={:?} request_id={:?} pending_messages={} queued={}",
                app.remote_session_id,
                recovery.request_id(),
                app.pending_soft_interrupts.len(),
                app.queued_messages.len()
            ));
            app.soft_interrupt_recovery = Some(recovery);
        }
        Err(err) => {
            app.soft_interrupt_recovery = Some(SoftInterruptRecovery::RetryClear(Instant::now()));
            app.push_display_message(DisplayMessage::error(format!(
                "Failed to recover queued interleave message: {err}"
            )));
            app.set_status_notice("Queued interleave recovery failed");
        }
    }
    false
}
