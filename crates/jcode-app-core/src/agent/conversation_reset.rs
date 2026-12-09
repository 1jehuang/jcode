use super::*;
use anyhow::Context;

impl Agent {
    pub(super) fn checkpoint_user_input(
        &mut self,
        prompt: &str,
        has_images: bool,
        synthetic: bool,
    ) -> Option<String> {
        if synthetic || !crate::session::is_authentic_user_input(prompt, has_images) {
            return None;
        }
        // The file snapshot is optional: a failed one (for example an
        // interrupted mutation that conflicts with an external edit) must not
        // block the prompt, which is still saved to the transcript.
        match self.session.create_rewind_checkpoint(prompt) {
            Ok(checkpoint) => Some(checkpoint.id),
            Err(error) => {
                logging::warn(&format!("Rewind checkpoint capture failed: {error:#}"));
                None
            }
        }
    }

    pub(super) fn bind_user_checkpoint(&mut self, checkpoint_id: Option<String>) -> Result<()> {
        if let Some(checkpoint_id) = checkpoint_id {
            let input_id = self
                .session
                .messages
                .last()
                .context("Checkpoint input was not appended")?
                .id
                .clone();
            if let Err(error) = self
                .session
                .bind_rewind_checkpoint(&checkpoint_id, &input_id)
            {
                logging::warn(&format!("Rewind checkpoint binding failed: {error:#}"));
            }
        }
        Ok(())
    }

    pub fn rewind_checkpoints(&self) -> Result<Vec<jcode_session_types::RewindCheckpoint>, String> {
        self.session.rewind_checkpoints()
    }

    pub async fn rewind_checkpoint(
        &mut self,
        checkpoint_id: &str,
        mode: jcode_session_types::RewindMode,
    ) -> Result<jcode_session_types::RewindResult, String> {
        let _mutation = self
            .claim_runtime_mutation()
            .map_err(|error| error.to_string())?;
        let previous_len = self.session.messages.len();
        let undo = (mode == jcode_session_types::RewindMode::ConversationOnly
            && checkpoint_id.starts_with("assistant:"))
        .then(|| self.capture_rewind_undo_snapshot());
        let result = self.session.rewind_checkpoint(checkpoint_id, mode).await;
        if mode.restores_conversation() && self.session.messages.len() < previous_len {
            self.provider_session_id = None;
            self.reset_runtime_state_for_session_change();
            // The broad reset clears the old slot. Assistant rewind only changes
            // the transcript, so its retained sidecar metadata can support undo.
            self.rewind_undo_snapshot = undo;
            // Mark this before awaiting: errors or cancellation must prevent a
            // later turn from resuming the provider's discarded branch.
            self.provider_conversation_reset_pending = true;
            let provider_reset = self.ensure_provider_conversation_reset().await;
            if let Err(error) = provider_reset {
                return Err(match result {
                    Ok(_) => format!("Conversation rewound, but provider reset failed: {error:#}"),
                    Err(original) => format!("{original}; provider reset failed: {error:#}"),
                });
            }
        }
        result
    }

    fn capture_rewind_undo_snapshot(&self) -> RewindUndoSnapshot {
        RewindUndoSnapshot {
            messages: self.session.messages.clone(),
            visible_message_count: self.session.rewind_target_count(),
        }
    }

    pub(super) async fn ensure_provider_conversation_reset(&mut self) -> Result<()> {
        if self.provider_conversation_reset_pending {
            // Retain the retry gate if reset fails or is cancelled.
            let compaction = self.registry.compaction();
            {
                let mut manager = compaction.write().await;
                let cap = manager.context_cap_override();
                let provider = manager.active_provider().map(str::to_owned);
                let mode = manager.mode();
                manager.reset();
                manager.set_budget_for_provider(
                    self.provider.input_token_limit(),
                    provider.as_deref().unwrap_or(""),
                );
                manager.set_context_cap_override(cap);
                manager.set_mode(mode);
                manager.seed_restored_stored_messages_with(&self.session.messages);
            }
            self.provider.reset_conversation_state().await?;
            self.provider_conversation_reset_pending = false;
        }
        Ok(())
    }

    /// Clear conversation history
    pub fn clear(&mut self) {
        let preserve_canary = self.session.is_canary;
        let preserve_testing_build = self.session.testing_build.clone();
        let preserve_debug = self.session.is_debug;
        let preserve_working_dir = self.session.working_dir.clone();

        self.session.mark_closed();
        self.finish_concurrency_tracking();
        self.persist_session_best_effort("pre-clear session close state");

        let mut new_session = Session::create(None, None);
        // begin_concurrency_tracking below writes the presence markers.
        new_session.mark_active_unregistered();
        new_session.model = Some(self.provider_model());
        new_session.provider_key = self.provider_key_for_new_session();
        new_session.is_canary = preserve_canary;
        new_session.testing_build = preserve_testing_build;
        new_session.is_debug = preserve_debug;
        new_session.working_dir = preserve_working_dir;
        new_session.ensure_initial_session_context_message();

        new_session.tool_allowlist = self.session.tool_allowlist.clone();
        self.session = new_session;
        self.provider.set_session_id(&self.session.id);
        self.begin_concurrency_tracking();
        self._tool_policy_registration = crate::tool::register_session_tool_policy(
            &self.session.id,
            self.allowed_tools.clone(),
            self.disabled_tools.clone(),
        );
        crate::tool::install_creation_ceiling(
            &self.session.id,
            self.session.tool_allowlist.as_deref(),
        );
        self.refresh_agents_md_snapshot();
        self.reconcile_explicit_provider_pin_route();
        self.reset_runtime_state_for_session_change();
        self.provider_session_id = None;
        self.seed_compaction_from_session();
        self.provider_conversation_reset_pending = true;
    }

    /// Clear provider session so the next turn sends full context.
    pub fn reset_provider_session(&mut self) {
        self.provider_session_id = None;
        self.session.provider_session_id = None;
        self.provider_conversation_reset_pending = true;
        self.persist_session_best_effort("provider session reset");
    }

    /// Rewind the conversation to a 1-based visible transcript message index.
    ///
    /// The index is interpreted against the same rendered transcript the TUI
    /// numbers in `/rewind` (user/assistant entries only, tool cards and
    /// system notices excluded). Mapping through raw stored messages instead
    /// would count tool-result messages the UI never numbers, sending
    /// `/rewind N` far earlier than the on-screen message N (issue #432).
    ///
    /// Provider-side resumable sessions are reset so the next request sends the
    /// truncated context from scratch instead of continuing from a stale upstream
    /// conversation.
    pub fn rewind_to_message(&mut self, message_index: usize) -> Result<usize, String> {
        let _mutation = self
            .claim_runtime_mutation()
            .map_err(|error| error.to_string())?;
        let message_count = self.session.rewind_target_count();
        let stored_len = self
            .session
            .rewind_stored_len_for_message(message_index)
            .ok_or_else(|| {
                format!(
                    "Invalid message number: {}. Valid range: 1-{}",
                    message_index, message_count
                )
            })?;

        let removed = message_count - message_index;
        let previous_len = self.session.messages.len();
        let undo = self.capture_rewind_undo_snapshot();
        let result = self.session.rewind_conversation_to_len(stored_len);
        if self.session.messages.len() < previous_len {
            self.provider_session_id = None;
            self.reset_runtime_state_for_session_change();
            self.rewind_undo_snapshot = Some(undo);
            self.provider_conversation_reset_pending = true;
        }
        result.map_err(|error| format!("{error:#}"))?;
        Ok(removed)
    }

    pub fn undo_rewind(&mut self) -> Result<usize, String> {
        let _mutation = self
            .claim_runtime_mutation()
            .map_err(|error| error.to_string())?;
        let Some(snapshot) = self.rewind_undo_snapshot.clone() else {
            return Err("No rewind to undo.".to_string());
        };

        let current_count = self.session.rewind_target_count();
        let restored = snapshot.visible_message_count.saturating_sub(current_count);
        let previous_ids: Vec<_> = self.session.messages.iter().map(|m| m.id.clone()).collect();
        let result = self.session.restore_rewind_messages(snapshot.messages);
        let changed = !self
            .session
            .messages
            .iter()
            .map(|m| &m.id)
            .eq(previous_ids.iter());
        if result.is_ok() || changed {
            // Never resume the old provider branch, even when undo restores its
            // transcript. Reset also consumes the one-slot in-memory snapshot.
            self.provider_session_id = None;
            self.reset_runtime_state_for_session_change();
            self.provider_conversation_reset_pending = true;
        }
        result.map_err(|error| format!("{error:#}"))?;
        Ok(restored)
    }
}
