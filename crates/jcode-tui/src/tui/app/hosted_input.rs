//! A lost connection is not a rejection. Nothing in this list participates in
//! dispatch, retry, queue draining or the serverless receipt protocol. It holds
//! only editable human input in the client's existing composer handoff.
use super::{App, DisplayMessage, commands, helpers, input};

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Draft {
    pub session: String,
    text: String,
    images: Vec<(String, String)>,
}

const HELD: &str = "Ctrl+S: review held input in an empty composer. Nothing resent.";

// Only exact pre-admission refusals can say "Not sent." A busy owner can be
// this chat's receipt watcher, not necessarily another window. Never infer
// this from a substring in a provider or tool error.
pub(super) fn busy_notice(reason: &str) -> Option<&'static str> {
    const LEGACY: &str =
        "hosted turn outcome unknown: session already has an active turn in another window";
    match reason.strip_prefix("Stream error: ").unwrap_or(reason) {
        crate::serverless_client::HOSTED_BUSY | LEGACY => {
            Some("Not sent. The previous turn is still running or being checked.")
        }
        message => crate::serverless_client::pending_check_notice(message),
    }
}

impl App {
    // The model header cache is not a provider acknowledgement. Until History,
    // a local-looking hint must not mask a hosted launch or session stub.
    pub(super) fn hosted_input_guard(&self) -> bool {
        self.is_serverless_session()
            || (self.is_remote
                && (self.remote_provider_name.is_none() || self.remote_session_facts_provisional)
                && (self.session.has_serverless_route()
                    || crate::tui::serverless_runtime_label().is_some()))
    }

    // A timer held after a definitive refusal is not an in-flight send. A
    // successful socket write, on the other hand, may already have run tools.
    pub(super) fn hosted_send_in_flight(&self) -> bool {
        self.rate_limit_pending_message.is_some()
            && (self.is_processing
                || self.current_message_id.is_some()
                || self.rate_limit_reset.is_none())
            && self.hosted_input_guard()
    }

    fn input_session(&self) -> &str {
        self.remote_session_id
            .as_deref()
            .or(self.resume_session_id.as_deref())
            .unwrap_or(&self.session.id)
    }

    // A local witness can veto automatic dispatch, never authorize it. Read
    // the receipt only when there is actual input, not on every render tick.
    pub(super) fn hosted_input_block(&self) -> Option<&'static str> {
        if !self.is_remote
            || self.is_replay
            || !self.hosted_input_guard()
            || crate::tui::is_ssh_remote()
        {
            return None;
        }
        let session = self.input_session();
        if crate::serverless_client::pending_turn_id(session).is_some() {
            Some("Not sent. Check the previous turn before submitting a new message.")
        } else if crate::serverless_client::unknown_turn_code(session).is_some() {
            Some("Not sent. Check the unknown tool outcome in the original workspace.")
        } else {
            None
        }
    }

    pub(super) fn hold_deferred_hosted_input(
        &mut self,
        prepared: input::PreparedInput,
        notice: &'static str,
    ) {
        self.submit_input_on_startup = false;
        self.startup_submit_deferred_reason = None;
        // An earlier offline Enter may have been queued before the receipt
        // appeared. It needs review too, even if History arrives after recovery.
        if !self.is_processing && self.current_message_id.is_none() && self.has_automatic_input() {
            self.hold_hosted_followups();
        }
        self.hold_hosted_input(prepared.expanded, prepared.images);
        self.set_status_notice(notice);
    }

    pub(super) fn has_automatic_input(&self) -> bool {
        self.has_queued_followups()
            || !self.queued_commands.is_empty()
            || self.submit_input_on_startup
            || self.pending_prompt_before_history.is_some()
            || self.pending_prompt_after_model_switch.is_some()
            || self.pending_fallback_resend.is_some()
            || self.rate_limit_pending_message.is_some()
    }

    // Disarm every automatic source of *new* input. Simply returning from a
    // queue drain would submit it unreviewed as soon as the watcher finished.
    pub(super) fn hold_hosted_followups(&mut self) {
        self.expire_local_resume_offer();
        self.hold_hosted_sends(true);
        self.pending_queued_dispatch = false;
        self.reload_recovery_dispatch_pending = false;
        self.cloud_recovery_auto_pending = false;
        self.hidden_queued_system_messages.clear();

        if let Some(payload) = self.pending_fallback_resend.take() {
            self.hold_hosted_input(payload.content, payload.images);
        }
        for prepared in [
            self.pending_prompt_after_model_switch.take(),
            self.pending_prompt_before_history.take(),
        ]
        .into_iter()
        .flatten()
        {
            self.hold_hosted_input(prepared.expanded, prepared.images);
        }
        // Preserve the live composer. A headed launch can stage attachments
        // without markers, even an image on its own with no text to submit.
        if std::mem::take(&mut self.submit_input_on_startup) {
            self.startup_submit_deferred_reason = None;
            let at_end = self.cursor_pos == self.input.len();
            self.show_hosted_attachment_markers(0);
            if at_end {
                self.cursor_pos = self.input.len();
            }
        }
        // Preserve trailing text-only commands even when there are fewer
        // attachment entries than commands in a restored queue.
        let attachments = std::mem::take(&mut self.queued_command_attachments)
            .into_iter()
            .chain(std::iter::repeat_with(Vec::new));
        let commands = std::mem::take(&mut self.queued_commands);
        for (command, images) in commands.into_iter().zip(attachments) {
            self.hold_hosted_input(command, images);
        }
        if let Some(text) = self.interleave_message.take() {
            let images = std::mem::take(&mut self.interleave_images);
            self.hold_hosted_input(text, images);
        }
        // All queued prompts already share one remapped attachment list.
        let queued = std::mem::take(&mut self.queued_messages);
        let (messages, _, _) = helpers::partition_queued_messages(queued, Vec::new());
        let images = std::mem::take(&mut self.queued_images);
        self.hold_hosted_input(messages.join("\n\n"), images);
    }

    pub(super) fn held_hosted_inputs(&self, include_turn: bool) -> Vec<Draft> {
        let session = self.input_session();
        let mut drafts = Vec::new();
        if include_turn
            && let Some(pending) = &self.rate_limit_pending_message
            && (!pending.content.is_empty() || !pending.images.is_empty())
            && !(pending.is_system
                && pending.images.is_empty()
                && commands::is_poke_message(&pending.content))
        {
            // A dispatched queue entry is marked is_system even when its
            // content is human input. Never copy the hidden reminder.
            drafts.push(Draft {
                session: session.to_owned(),
                text: pending.content.clone(),
                images: pending.images.clone(),
            });
        }
        // ACK is not injection. Keep sent interrupts separate, keyed by the
        // original request id, even when two attachments have identical text.
        for (slot, text) in self.pending_soft_interrupts.iter().enumerate() {
            let images = self
                .sent_soft_interrupts
                .get(slot)
                .filter(|(_, sent)| sent == text)
                .and_then(|(id, _)| {
                    self.pending_soft_interrupt_images
                        .iter()
                        .find(|(request, _)| request == id)
                })
                .map_or_else(Vec::new, |(_, images)| images.clone());
            drafts.push(Draft {
                session: session.to_owned(),
                text: text.clone(),
                images,
            });
        }
        drafts
    }

    pub(super) fn hold_hosted_sends(&mut self, include_turn: bool) {
        if !include_turn && self.pending_soft_interrupts.is_empty() {
            return;
        }
        let drafts = self.held_hosted_inputs(include_turn);
        self.hosted_drafts.extend(drafts);
        self.clear_pending_soft_interrupt_tracking();
        if include_turn {
            self.clear_pending_remote_retry();
            self.last_submitted_input = None;
            self.overnight_auto_poke = None;
            self.stop_timed_loop();
            commands::clear_queued_poke_messages(self);
        }
        self.show_hosted_drafts();
    }

    pub(super) fn hold_hosted_input(&mut self, text: String, images: Vec<(String, String)>) {
        if !text.is_empty() || !images.is_empty() {
            self.hosted_drafts.push(Draft {
                session: self.input_session().to_owned(),
                text,
                images,
            });
            self.show_hosted_drafts();
        }
    }

    /// Drop a held record once a fallback resend has actually sent it. The
    /// auto-retry-disabled path holds the failed prompt, and the error handler
    /// stages the same prompt for fallback; without this, Ctrl+S can restore a
    /// request that was already resent. Removes only the newest matching
    /// record: separate inputs can have identical contents because each hold
    /// appends a new record, and only one of them was resent.
    pub(super) fn release_held_input(&mut self, text: &str, images: &[(String, String)]) {
        let session = self.input_session().to_owned();
        let newest = self.hosted_drafts.iter().rposition(|draft| {
            draft.session == session && draft.text == text && draft.images == images
        });
        if let Some(index) = newest {
            self.hosted_drafts.remove(index);
        }
    }

    fn hosted_draft_index(&self) -> Option<usize> {
        if self.hosted_drafts.is_empty()
            || self.is_replay
            || !(self.is_serverless_session()
                // A failed queued follow-up held with auto-retry disabled is
                // not hosted-only: `process_remote_followups` dispatches it
                // with `is_system` on any remote session, and the disabled
                // drop holds its text and images as one record. Without a
                // recall gate here the held input would be unreachable
                // outside serverless (greptile PRRT_kwDOQz8JRs7KJK1-).
                || (self.is_remote && self.remote_provider_name.is_some()))
        {
            return None;
        }
        self.hosted_drafts
            .iter()
            .position(|d| d.session == self.input_session())
    }

    pub(super) fn has_hosted_draft(&self) -> bool {
        self.hosted_draft_index().is_some()
    }

    // Held records are private state; tests read them through this accessor
    // instead of widening the `Draft` fields.
    #[cfg(test)]
    pub(super) fn held_draft_texts_and_images(&self) -> Vec<(String, Vec<(String, String)>)> {
        self.hosted_drafts
            .iter()
            .map(|draft| (draft.text.clone(), draft.images.clone()))
            .collect()
    }

    pub(super) fn show_hosted_drafts(&mut self) {
        if self.has_hosted_draft()
            && !self
                .display_messages()
                .iter()
                .rev()
                .take(2)
                .any(|row| row.role == "system" && row.content == HELD)
        {
            self.push_display_message(DisplayMessage::system(HELD));
        }
    }

    // Called only from the input-stash hotkey. Keep normal drafts (including
    // attachment-only input) and any existing Ctrl+S stash independent.
    pub(super) fn recall_hosted_draft(&mut self) -> bool {
        if !self.input.is_empty()
            || self.pending_images.iter().any(|(_, data)| !data.is_empty())
            || self.submit_input_on_startup
        {
            return false;
        }
        let Some(index) = self.hosted_draft_index() else {
            return false;
        };
        let draft = self.hosted_drafts.remove(index);
        self.input = draft.text;
        // Esc leaves empty slots for Ctrl+Z. Keep the held payload separate
        // so its markers cannot reactivate or replace a detached attachment.
        let offset = self.pending_images.len();
        input::offset_image_markers(&mut self.input, draft.images.len(), offset);
        self.pending_images.extend(draft.images);
        self.show_hosted_attachment_markers(offset);
        self.cursor_pos = self.input.len();
        self.reset_tab_completion();
        self.sync_model_picker_preview_from_input();
        self.set_status_notice("Review only. Check the chat and workspace before sending.");
        true
    }

    fn show_hosted_attachment_markers(&mut self, offset: usize) {
        for (index, (mime, data)) in self.pending_images.iter().enumerate().skip(offset) {
            if data.is_empty() {
                continue;
            }
            let marker = crate::tui::attachment::marker(mime, index + 1);
            if !self.input.contains(&marker) {
                if !self.input.is_empty() {
                    self.input.push(' ');
                }
                self.input.push_str(&marker);
            }
        }
    }
}
