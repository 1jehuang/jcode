//! A lost connection is not a rejection. Nothing in this list participates in
//! dispatch, retry, queue draining or the serverless receipt protocol. It holds
//! only editable human input in the client's existing composer handoff.
use super::{App, DisplayMessage, commands, input};

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Draft {
    pub session: String,
    text: String,
    images: Vec<(String, String)>,
}

const HELD: &str = "Ctrl+S: review held input in an empty composer. Nothing resent.";

// Both daemon versions refuse the new message *before* admission. The owner
// can be this chat's receipt watcher, not necessarily another window. Never
// infer this from a substring in a provider or tool error.
pub(super) fn busy_notice(reason: &str) -> Option<&'static str> {
    const LEGACY: &str =
        "hosted turn outcome unknown: session already has an active turn in another window";
    match reason.strip_prefix("Stream error: ").unwrap_or(reason) {
        crate::serverless_client::HOSTED_BUSY | LEGACY => {
            Some("Not sent. The previous turn is still running or being checked.")
        }
        _ => None,
    }
}

impl App {
    // During startup the app may only have the original session stub. Once
    // connected, the daemon's provider wins (including after switching local).
    pub(super) fn hosted_input_guard(&self) -> bool {
        self.is_serverless_session()
            || (self.is_remote
                && self.remote_provider_name.is_none()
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

    pub(super) fn held_hosted_inputs(&self, include_turn: bool) -> Vec<Draft> {
        let session = self.input_session();
        let mut drafts = Vec::new();
        if include_turn
            && let Some(pending) = &self.rate_limit_pending_message
            && (!pending.content.is_empty() || !pending.images.is_empty())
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
            let id = self
                .sent_soft_interrupts
                .get(slot)
                .filter(|(_, sent)| sent == text)
                .map(|(id, _)| *id);
            let images = self
                .pending_soft_interrupt_images
                .iter()
                .find(|(request, _)| Some(*request) == id)
                .map(|(_, images)| images.clone())
                .unwrap_or_default();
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

    fn hosted_draft_index(&self) -> Option<usize> {
        if self.hosted_drafts.is_empty() || self.is_replay || !self.is_serverless_session() {
            return None;
        }
        self.hosted_drafts
            .iter()
            .position(|d| d.session == self.input_session())
    }

    pub(super) fn has_hosted_draft(&self) -> bool {
        self.hosted_draft_index().is_some()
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
        for (index, (mime, _)) in self.pending_images.iter().enumerate().skip(offset) {
            let marker = crate::tui::attachment::marker(mime, index + 1);
            if !self.input.contains(&marker) {
                if !self.input.is_empty() {
                    self.input.push(' ');
                }
                self.input.push_str(&marker);
            }
        }
        self.cursor_pos = self.input.len();
        self.reset_tab_completion();
        self.sync_model_picker_preview_from_input();
        self.set_status_notice("Review only. Check the chat and workspace before sending.");
        true
    }
}
