//! A serverless turn runs through a private daemon, but its conversation is
//! stored here. Resume that conversation, not the possibly committed request.

use super::*;

impl App {
    fn can_resume_locally(&self) -> bool {
        self.is_remote
            && !self.is_replay
            && !crate::tui::is_ssh_remote()
            && self.is_serverless_session()
            && !self.should_quit
            && !self.is_processing
            && self.current_message_id.is_none()
            && self.rate_limit_pending_message.is_none()
            && self.rate_limit_reset.is_none()
            && self.pending_provider_failover.is_none()
            && self.pending_automatic_failover_route.is_none()
            && self.pending_automatic_failover_request_id.is_none()
            && self.pending_fallback_resend.is_none()
            && !self.cloud_handoff_blocks_work()
            && !self.has_queued_followups()
            && self.queued_commands.is_empty()
            && self.pending_soft_interrupts.is_empty()
            && self.pending_soft_interrupt_requests.is_empty()
    }

    pub(super) fn offer_local_resume(&mut self) -> bool {
        let Some(id) = self.remote_session_id.as_deref() else {
            return false;
        };
        if !self.can_resume_locally() || self.local_resume_offer.as_deref() == Some(id) {
            return false;
        }
        self.local_resume_offer = Some(id.to_owned());
        self.push_display_message(DisplayMessage::system(
            "↪ Press F2 to resume this session locally without resending.",
        ));
        true
    }

    pub(super) fn handle_local_resume_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if code != KeyCode::F(2) || !modifiers.is_empty() {
            return false;
        }
        let Some(id) = self.local_resume_offer.as_deref() else {
            return false;
        };
        if self.remote_session_id.as_deref() != Some(id) || !self.can_resume_locally() {
            return false;
        }
        // Never replace the daemon's full transcript with the client's startup
        // stub, or leave this terminal if there is no local copy to reopen.
        if !Session::load_startup_stub(id).is_ok_and(|saved| saved.id == id) {
            self.set_status_notice("No local session saved yet. Press F2 to try again.");
            return true;
        }
        if let Err(error) = self.save_local_resume_draft(id) {
            self.push_display_message(DisplayMessage::error(format!(
                "Stayed on serverless. Could not save the draft: {error}"
            )));
            return true;
        }
        self.restart_local_requested = self.local_resume_offer.take();
        self.clear_pending_fallback_offer();
        self.should_quit = true;
        true
    }

    // A normal reload may submit a held prompt on startup. This transition is
    // deliberately draft-only, even for a turn with completed tool calls.
    fn save_local_resume_draft(&self, id: &str) -> Result<()> {
        let path = crate::storage::jcode_dir()?.join(format!("client-input-{id}"));
        let input = input::expand_paste_placeholders(self, &self.input);
        let cursor = if input == self.input {
            self.cursor_pos
        } else {
            input.len()
        };
        let draft = serde_json::json!({
            "input": input,
            "cursor": cursor,
            "pending_images": self.pending_images.iter().map(|(media_type, data)| {
                serde_json::json!({"media_type": media_type, "data": data})
            }).collect::<Vec<_>>(),
            "submit_on_restore": false,
            "startup_status_notice": "Local session · prompt not resent",
        });
        crate::storage::write_json_secret(&path, &draft)
    }
}
