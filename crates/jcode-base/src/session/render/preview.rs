//! A local startup preview is neither a model transcript nor a paging source.
//! Release the bodies of provably hidden turns as each snapshot batch arrives.
//! Keep all message IDs, positions and usage receipts for replay and accounting.

use super::{
    COMPACTED_HISTORY_MIN_RENDERABLE_TO_TRUNCATE, COMPACTED_HISTORY_MIN_TURNS_TO_TRUNCATE,
    DEFAULT_VISIBLE_COMPACTED_HISTORY_MESSAGES, RenderedImage, RenderedMessage, Role, Session,
    render_history, stored_message_is_user_turn, stored_message_renders_visible_message,
};
use crate::session::{StoredMessage, is_visible_conversation_message};
use std::collections::VecDeque;

#[derive(Clone, Copy, Default)]
pub(super) struct Prefix {
    pub(super) stored: usize,
    pub(super) visible: usize,
    pub(super) prompts: usize,
}

#[derive(Default)]
pub(in crate::session) struct PreviewTracker {
    hint: usize,
    seen: Prefix,
    skipped: Prefix,
    turns: VecDeque<Prefix>,
    kept_title_prompt: bool,
}

impl PreviewTracker {
    pub(in crate::session) fn observe(&mut self, messages: &mut [StoredMessage]) {
        let end = self.hint.min(messages.len());
        let start = self.skipped.stored;
        // Leave a suffix which by itself passes *both* truncation guards
        // and contains the whole turn around the default visible window.
        // This lets the ordinary renderer choose the identical start row,
        // even for a very long turn or many invisible tool-only messages.
        for message in &messages[self.seen.stored..end] {
            if stored_message_is_user_turn(message) {
                self.turns.push_back(self.seen);
                self.seen.prompts += 1;
            }
            self.seen.stored += 1;
            self.seen.visible += usize::from(stored_message_renders_visible_message(message));
            while let Some(&boundary) = self.turns.front()
                && self.seen.prompts - boundary.prompts > COMPACTED_HISTORY_MIN_TURNS_TO_TRUNCATE
                && self.seen.visible - boundary.visible
                    >= COMPACTED_HISTORY_MIN_RENDERABLE_TO_TRUNCATE
                        .max(DEFAULT_VISIBLE_COMPACTED_HISTORY_MESSAGES)
            {
                self.skipped = boundary;
                self.turns.pop_front();
            }
        }
        if start == self.skipped.stored {
            return;
        }
        let empty = jcode_message_types::SharedContent::default();
        for message in &mut messages[start..self.skipped.stored] {
            // Backfilling a legacy title must still find exactly its first
            // real prompt, not a now-empty synthetic user message before it.
            if !self.kept_title_prompt && message.role == Role::User {
                self.kept_title_prompt = is_visible_conversation_message(message);
                continue;
            }
            message.content = empty.clone();
        }
    }
}

/// A display-only local preview. Its partial transcript is deliberately
/// private: callers can render it or take a non-checkpointable client stub.
pub struct RemoteStartupPreview {
    session: Session,
    skipped: Prefix,
}

impl RemoteStartupPreview {
    /// The existing startup stub saves an extra pass to find the compaction
    /// metadata, which follows the array on disk. Treat it only as a hint.
    pub fn load(session_id: &str, compacted_hint: usize) -> anyhow::Result<Self> {
        let mut tracker = PreviewTracker {
            hint: compacted_hint,
            ..Default::default()
        };
        let (mut session, duplicates) = Session::read_remote_startup(session_id, &mut tracker)?;
        let mut skipped = tracker.skipped;
        let compacted = session.compaction.as_ref().map_or(0, |c| c.compacted_count);
        if skipped.stored > 0 && (duplicates != 0 || compacted < tracker.seen.stored) {
            // The snapshot was repaired or compaction moved backwards during
            // replay. Discard the speculative view before retrying in full.
            drop(session);
            session = Session::load_for_remote_startup(session_id)?;
            skipped = Prefix::default();
        }
        Ok(Self { session, skipped })
    }

    pub fn render(&self) -> (Vec<RenderedMessage>, Vec<RenderedImage>) {
        let (messages, images, _) = render_history(
            &self.session,
            DEFAULT_VISIBLE_COMPACTED_HISTORY_MESSAGES,
            false,
            self.skipped,
        );
        (messages, images)
    }

    pub fn into_client_stub(mut self) -> (Session, crate::protocol::TokenUsageTotals) {
        let totals = self.session.token_usage_totals();
        self.session.strip_transcript_for_remote_client();
        (self.session, totals)
    }
}
