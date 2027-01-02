//! Composer persistence across reloads.

use super::*;

impl App {
    pub(in super::super) fn save_input_for_reload(&self, session_id: &str) {
        // During history search the composer holds a preview, not the draft.
        let (input, cursor, images, pasted) = match &self.prompt_history_search {
            Some(search) => (
                &search.original.input,
                search.original.cursor_pos,
                &search.original.pending_images,
                &search.original.pasted_contents,
            ),
            None => (
                &self.input,
                self.cursor_pos,
                &self.pending_images,
                &self.pasted_contents,
            ),
        };
        let hosted = self.hosted_input_guard();
        let hold_turn = self.hosted_send_in_flight();
        let resumable = self
            .rate_limit_pending_message
            .as_ref()
            .filter(|_| !hosted && !self.reload_input_unclassified);
        let resume_prompt = resumable.filter(|pending| {
            !pending.auto_retry
                && !pending.is_system
                && (!pending.content.trim().is_empty() || !pending.images.is_empty())
        });
        // A queued follow-up that was dequeued and is currently in flight lives
        // only in `rate_limit_pending_message` (is_system). Without a scheduled
        // retry reset, that shape has no dispatch path after a restore (the
        // tick resend requires `rate_limit_reset`), so persist it back into
        // the queued/hidden lists instead; the restored queue re-sends it once
        // the turn is proven idle (issue #391).
        let inflight_continuation = resumable.filter(|pending| {
            pending.is_system
                && self.rate_limit_reset.is_none()
                && (!pending.content.trim().is_empty() || pending.system_reminder.is_some())
        });
        if input.is_empty()
            && images.is_empty()
            && self.queued_messages.is_empty()
            && self.queued_commands.is_empty()
            && self.hidden_queued_system_messages.is_empty()
            && self.interleave_message.is_none()
            && self.pending_soft_interrupts.is_empty()
            && self.pending_soft_interrupt_requests.is_empty()
            && self.rate_limit_pending_message.is_none()
            && !self.hosted_drafts.iter().any(|d| d.session == session_id)
            && resume_prompt.is_none()
            && !self.observe_mode_enabled
            && !self.split_view_enabled
            && !self.todos_view_enabled
            && !self.todo_confidence_spike_challenged
            && self.last_todo_ownership_fingerprint.is_none()
            && self.final_response_todo_fingerprint.is_none()
            && self.peer_poke_fingerprint.is_none()
        {
            // Nothing to save, but a stale file from an earlier run could
            // still hold old queued messages/input. Leaving it behind would
            // resurrect that stale state on the next restore. Only remove
            // clearly stale files: another client attached to the same session
            // may have just saved ITS queued messages during the same reload
            // handoff, and deleting a fresh file here would drop them.
            if let Ok(jcode_dir) = crate::storage::jcode_dir() {
                let path = jcode_dir.join(format!("client-input-{}", session_id));
                let is_stale = std::fs::metadata(&path)
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|mtime| mtime.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(300));
                if is_stale {
                    let _ = std::fs::remove_file(&path);
                }
            }
            return;
        }
        if let Ok(jcode_dir) = crate::storage::jcode_dir() {
            let path = jcode_dir.join(format!("client-input-{}", session_id));
            // Neither a lost write acknowledgement nor a quiet reload proves
            // that a hosted turn/interrupt was never accepted. These payloads
            // must not share the queue's attachment numbering or retry timers.
            let in_flight = if hosted {
                self.held_hosted_inputs(hold_turn)
            } else {
                Vec::new()
            };
            let hosted_drafts: Vec<_> = self
                .hosted_drafts
                .iter()
                .chain(&in_flight)
                .filter(|d| d.session == session_id)
                .collect();
            let skip_retry =
                hold_turn || resume_prompt.is_some() || inflight_continuation.is_some();
            let rate_limit_reset_in_ms = if skip_retry {
                None
            } else {
                self.rate_limit_reset.map(|reset| {
                    let now = Instant::now();
                    if reset <= now {
                        0
                    } else {
                        (reset - now).as_millis().min(u64::MAX as u128) as u64
                    }
                })
            };
            let rate_limit_pending_message = if skip_retry {
                None
            } else {
                self.rate_limit_pending_message.as_ref().map(|pending| {
                    serde_json::json!({
                        "content": pending.content,
                        "images": pending.images,
                        "is_system": pending.is_system,
                        "jarvis_voice": pending.jarvis_voice,
                        "system_reminder": pending.system_reminder,
                        "auto_retry": pending.auto_retry,
                        "retry_attempts": pending.retry_attempts,
                    })
                })
            };
            let mut queued_messages = self.queued_messages.clone();
            let mut hidden_queued_system_messages = self.hidden_queued_system_messages.clone();
            // apply_restored_reload_input prepends the unsent interleave and
            // unacknowledged interrupts to the normal queue, in that order.
            // Store one parallel list of payloads in exactly that order too.
            let mut queued_images = Vec::new();
            if self
                .interleave_message
                .as_ref()
                .is_some_and(|msg| !msg.trim().is_empty())
            {
                queued_images.extend(self.interleave_images.iter());
            }
            let mut pending_soft_interrupt_resend = Vec::new();
            for (id, content) in self
                .pending_soft_interrupt_requests
                .iter()
                .filter(|_| !hosted)
            {
                let mut text = content.clone();
                if let Some((_, images)) = self
                    .pending_soft_interrupt_images
                    .iter()
                    .find(|(request, _)| request == id)
                {
                    input::offset_image_markers(&mut text, images.len(), queued_images.len());
                    queued_images.extend(images.iter());
                }
                pending_soft_interrupt_resend.push(text);
            }
            if let Some(reminder) = inflight_continuation.and_then(|p| p.system_reminder.clone()) {
                hidden_queued_system_messages.insert(0, reminder);
            }
            let inflight = inflight_continuation.filter(|p| !p.content.trim().is_empty());
            let offset = queued_images.len() + inflight.map_or(0, |p| p.images.len());
            for queued in &mut queued_messages {
                input::offset_image_markers(queued, self.queued_images.len(), offset);
            }
            if let Some(pending) = inflight {
                let mut text = pending.content.clone();
                input::offset_image_markers(&mut text, pending.images.len(), queued_images.len());
                queued_images.extend(pending.images.iter());
                queued_messages.insert(0, text);
            }
            queued_images.extend(self.queued_images.iter());
            let resume_input = resume_prompt.map(|pending| pending.content.as_str());
            let resume_images = resume_prompt.map(|pending| pending.images.as_slice());
            let rate_limit_reset_in_ms =
                rate_limit_reset_in_ms.or_else(|| resume_prompt.map(|_| 0));
            let data = serde_json::json!({
                "cursor": resume_input.map(|input| input.len()).unwrap_or(cursor),
                "input": resume_input.unwrap_or(input.as_str()),
                // A resent prompt is already expanded.
                "pasted_contents": if resume_prompt.is_some() { &[][..] } else { pasted.as_slice() },
                "active_skill": resume_prompt.and(self.active_skill.as_ref()),
                "pending_images": resume_images.unwrap_or(images.as_slice()).iter().map(|(media_type, data)| serde_json::json!({
                    "media_type": media_type,
                    "data": data,
                })).collect::<Vec<_>>(),
                "submit_on_restore": resume_prompt.is_some() || (self.reload_input_unclassified && self.submit_input_on_startup),
                "review_if_hosted": self.reload_input_unclassified,
                "hosted_drafts": (!self.reload_input_unclassified || !hosted_drafts.is_empty()).then_some(&hosted_drafts),
                "queued_messages": queued_messages,
                "queued_images": queued_images,
                "queued_commands": self.queued_commands,
                "queued_command_attachments": self.queued_command_attachments,
                "hidden_queued_system_messages": hidden_queued_system_messages,
                "interleave_message": self.interleave_message,
                "pending_soft_interrupts": if hosted { &[][..] } else { self.pending_soft_interrupts.as_slice() },
                "pending_soft_interrupt_resend": pending_soft_interrupt_resend,
                "rate_limit_pending_message": rate_limit_pending_message,
                "rate_limit_reset_in_ms": rate_limit_reset_in_ms,
                "observe_mode_enabled": self.observe_mode_enabled,
                "observe_page_markdown": self.observe_page_markdown,
                "observe_page_updated_at_ms": self.observe_page_updated_at_ms,
                "split_view_enabled": self.split_view_enabled,
                "todos_view_enabled": self.todos_view_enabled,
                "todo_confidence_spike_challenged": self.todo_confidence_spike_challenged,
                "last_todo_ownership_fingerprint": self.last_todo_ownership_fingerprint,
                "final_response_todo_fingerprint": self.final_response_todo_fingerprint,
                "peer_poke_fingerprint": self.peer_poke_fingerprint,
            });
            if hosted || self.reload_input_unclassified || !hosted_drafts.is_empty() {
                // Publish a single owner-only copy, with no stale .bak from
                // which an older client could pick up a dispatched message.
                let save = || -> anyhow::Result<()> {
                    let mut file = tempfile::NamedTempFile::new_in(&jcode_dir)?;
                    jcode_core::fs::set_permissions_owner_only(file.path())?;
                    serde_json::to_writer(&mut file, &data)?;
                    file.as_file().sync_all()?;
                    file.persist(&path)?;
                    Ok(())
                };
                if save().is_err() {
                    crate::logging::warn("Could not preserve hosted composer input for reload");
                }
            } else {
                let _ = std::fs::write(&path, data.to_string());
            }
        }
    }
}
