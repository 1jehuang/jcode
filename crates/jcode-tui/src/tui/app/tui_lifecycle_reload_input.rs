use super::*;

impl App {
    /// A pending reload-recovery continuation must run as its own turn before
    /// user follow-ups queued ahead of the reload are sent.
    pub(in crate::tui::app) fn reload_recovery_blocks_queue(&self) -> bool {
        self.reload_recovery_dispatch_pending && !self.hidden_queued_system_messages.is_empty()
    }

    pub(in crate::tui::app) fn apply_restored_reload_input(
        &mut self,
        restored: RestoredReloadInput,
    ) {
        let legacy = restored.hosted_drafts.is_none();
        if let Some(drafts) = restored.hosted_drafts {
            self.hosted_drafts.extend(drafts);
        }
        self.input = restored.input;
        self.cursor_pos = restored.cursor;
        self.pending_images = restored.pending_images;
        self.file_chips = restored.file_chips;
        // The restored chips came from disk, not the composer: prune any whose
        // path no longer appears in the restored text so a stale draft never
        // attaches files the user cannot see.
        let text = self.input.clone();
        self.file_chips
            .retain(|chip| super::input::file_chip_matches_input(&text, chip));
        self.submit_input_on_startup = restored.submit_on_restore
            && (!self.input.is_empty() || !self.pending_images.is_empty());
        crate::logging::info(&format!(
            "Startup input restored: submit_on_restore={} input_chars={} pending_images={} queued_messages={} hidden_system={} => submit_input_on_startup={}",
            restored.submit_on_restore,
            self.input.chars().count(),
            self.pending_images.len(),
            restored.queued_messages.len(),
            restored.hidden_queued_system_messages.len(),
            self.submit_input_on_startup,
        ));
        self.hidden_queued_system_messages = restored.hidden_queued_system_messages;
        if let Some(status_notice) = restored.startup_status_notice {
            self.set_status_notice(status_notice);
        } else if self.submit_input_on_startup {
            self.set_status_notice("Startup prompt queued");
        }
        if let Some((title, message)) = restored.startup_display_message {
            self.push_display_message(DisplayMessage::system(message).with_title(title));
        }
        self.interleave_message = None;
        self.interleave_images.clear();
        self.rate_limit_pending_message = restored.rate_limit_pending_message;
        self.rate_limit_reset = restored.rate_limit_reset;
        self.observe_page_markdown = restored.observe_page_markdown;
        self.observe_page_updated_at_ms = restored.observe_page_updated_at_ms;
        self.set_observe_mode_enabled(restored.observe_mode_enabled, restored.observe_mode_enabled);
        self.set_split_view_enabled(restored.split_view_enabled, restored.split_view_enabled);
        self.set_todos_view_enabled(restored.todos_view_enabled, restored.todos_view_enabled);
        self.todo_confidence_spike_challenged = restored.todo_confidence_spike_challenged;
        self.last_todo_ownership_fingerprint = restored.last_todo_ownership_fingerprint;
        self.final_response_todo_fingerprint = restored.final_response_todo_fingerprint;
        self.peer_poke_fingerprint = restored.peer_poke_fingerprint;
        self.todo_final_response_requested = self.final_response_todo_fingerprint.is_some();

        let mut queued_messages = restored.queued_messages;
        let mut recovered_followups = Vec::new();
        if let Some(interleave_message) = restored.interleave_message
            && !interleave_message.trim().is_empty()
        {
            recovered_followups.push(interleave_message);
        }
        let recovered_interrupts = restored
            .pending_soft_interrupt_resend
            .unwrap_or(restored.pending_soft_interrupts);
        if !recovered_interrupts.is_empty() {
            crate::logging::info(&format!(
                "Recovered {} pending soft interrupt(s) after reload; re-queueing them as normal follow-ups",
                recovered_interrupts.len()
            ));
            recovered_followups.extend(recovered_interrupts);
        }
        if !recovered_followups.is_empty() {
            let mut recovered_queue = recovered_followups;
            recovered_queue.append(&mut queued_messages);
            queued_messages = recovered_queue;
            self.set_status_notice("Recovered pending prompts after reload");
        }

        self.queued_messages = queued_messages;
        self.queued_images = restored.queued_images;
        self.queued_commands = restored.queued_commands;
        self.queued_command_attachments = restored.queued_command_attachments;
        // Old clients promoted dispatched prompts to startup submissions
        // with an immediate deadline. A fresh headed launch has no deadline.
        // Receipt recovery can finish even before we read this file. A hot
        // reexec is not a fresh headed launch, even with a modern snapshot.
        let ambiguous = (restored.review_if_hosted && self.has_automatic_input())
            || !self.hidden_queued_system_messages.is_empty()
            || (legacy
                && (self.rate_limit_reset.is_some()
                    || self.rate_limit_pending_message.is_some()
                    || !self.queued_messages.is_empty()
                    || !self.queued_commands.is_empty()));
        self.reload_input_unclassified = ambiguous
            && self.is_remote
            && (self.remote_provider_name.is_none() || self.remote_session_facts_provisional);
        if ambiguous && self.hosted_input_guard() {
            self.reload_input_unclassified = false;
            self.hold_hosted_reload_input();
        } else if self.has_automatic_input()
            && let Some(notice) = self.hosted_input_block()
        {
            // A watcher can finish before the first History. Do not lose a
            // saved retry or silently send this queue against a newer reply.
            self.hold_hosted_followups();
            self.set_status_notice(notice);
        }
        if self.has_queued_followups() {
            if self.is_remote {
                // Do not synthesize a processing turn for restored remote follow-ups.
                // After a reload, the server may still be running the previous turn;
                // the queue must remain a wait-until-turn-end queue until the history
                // bootstrap/Done event proves the remote turn is idle. The remote
                // post-connect/history/tick paths will dispatch once it is safe.
                self.set_status_notice("Restored queued follow-up after reload");
            } else {
                self.is_processing = true;
                self.status = ProcessingStatus::Sending;
                if self.processing_started.is_none() {
                    self.processing_started = Some(Instant::now());
                }
                self.pending_turn = true;
            }
        }
    }

    pub(in crate::tui::app) fn hold_hosted_reload_input(&mut self) {
        self.set_status_notice("Earlier input may have run. Check the chat before resending.");
        // Sent continuations and interleaves shared the waiting queue. There
        // is no safe boundary, so preserve their attachment order for review.
        self.hold_hosted_followups();
    }
}
