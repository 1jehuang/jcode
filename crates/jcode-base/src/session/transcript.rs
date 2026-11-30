//! Immutable transcript snapshots and stable reply selection for session services.
//!
//! Inbound tree: Session and rewind/render callers -> snapshot and selection
//! helpers. Outbound tree: StoredMessage/render -> detached snapshot values;
//! this module performs no persistence or client delivery.

use super::{Session, StoredMessage, render_messages_and_images_with_compacted_history};
use chrono::{DateTime, Utc};
use std::collections::HashSet;

/// The source used when selecting transcript content for a service operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptSelection {
    /// Include every stored message, including compacted and tool messages.
    All,
    /// Select one visible assistant reply using the shared transcript renderer.
    AssistantReply(usize),
}

/// Detached, revisioned transcript data safe to hand to another service.
#[derive(Debug, Clone)]
pub struct TranscriptSnapshot {
    pub session_id: String,
    pub revision: DateTime<Utc>,
    pub messages: Vec<StoredMessage>,
}

impl TranscriptSnapshot {
    pub fn from_session(session: &Session, selection: TranscriptSelection) -> Option<Self> {
        let messages = match selection {
            TranscriptSelection::All => session.messages.clone(),
            TranscriptSelection::AssistantReply(ordinal) => {
                let mut seen = HashSet::new();
                let (rendered, _, _) =
                    render_messages_and_images_with_compacted_history(session, usize::MAX);
                let message_ids = rendered
                    .into_iter()
                    .filter(|message| message.role == "assistant")
                    .filter_map(|message| message.stored_index)
                    .filter(|&index| seen.insert(session.messages[index].id.clone()))
                    .collect::<Vec<_>>();
                let index = *message_ids.get(ordinal)?;
                vec![session.messages[index].clone()]
            }
        };
        Some(Self {
            session_id: session.id.clone(),
            revision: session.updated_at,
            messages,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{ContentBlock, Role};

    fn text(value: &str) -> Vec<ContentBlock> {
        vec![ContentBlock::Text {
            text: value.into(),
            cache_control: None,
        }]
    }

    #[test]
    fn all_snapshot_is_detached_and_revisioned() {
        let mut session = Session::create_with_id("snapshot-source".into(), None, None);
        session.add_message(Role::User, text("prompt"));
        let snapshot = TranscriptSnapshot::from_session(&session, TranscriptSelection::All)
            .expect("all selection always exists");
        assert_eq!(snapshot.session_id, session.id);
        assert_eq!(snapshot.revision, session.updated_at);
        assert_eq!(snapshot.messages.len(), session.messages.len());
        assert_eq!(
            snapshot
                .messages
                .iter()
                .map(|message| &message.id)
                .collect::<Vec<_>>(),
            session
                .messages
                .iter()
                .map(|message| &message.id)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn assistant_selection_uses_rendered_reply_ordinals() {
        let mut session = Session::create_with_id("reply-source".into(), None, None);
        session.add_message(Role::User, text("first prompt"));
        session.add_message(Role::Assistant, text("first answer"));
        session.add_message(Role::User, text("second prompt"));
        session.add_message(Role::Assistant, text("second answer"));
        let snapshot =
            TranscriptSnapshot::from_session(&session, TranscriptSelection::AssistantReply(1))
                .expect("second assistant reply exists");
        assert_eq!(snapshot.messages.len(), 1);
        assert_eq!(snapshot.messages[0].id, session.messages[3].id);
        assert!(
            TranscriptSnapshot::from_session(&session, TranscriptSelection::AssistantReply(2),)
                .is_none()
        );
    }
}
