//! An injected human message looks just like a draft once it is journaled.
//! Only the original request can witness it, when consuming an explicit
//! gateway injection event. Keep the existing cursor readable by old windows
//! and never race the HTTP driver's rejection or unknown-effect cursor write.
use super::{Anchor, Cursor, LocalInput, Session, Tracking, UNVERIFIED, path, writable};
use crate::message::Role;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipts {
    turn_id: String,
    rows: Vec<[u8; 32]>,
}

impl Receipts {
    pub(super) fn new(turn_id: &str) -> Self {
        Self {
            turn_id: turn_id.to_owned(),
            rows: Vec::new(),
        }
    }

    // One file per session, not per turn. Its backup must not share the
    // cursor's .bak name. Neither backup is a source of evidence.
    fn path(session: &str) -> Result<std::path::PathBuf> {
        Ok(path(session)?.with_extension("interleaves.json"))
    }

    pub(super) fn load(session: &str, cursor: &Cursor) -> Result<Vec<[u8; 32]>> {
        let Some(pending) = &cursor.pending else {
            return Ok(Vec::new());
        };
        let bytes = match std::fs::read(Self::path(session)?) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let saved: Self = serde_json::from_slice(&bytes)?;
        Ok(if saved.turn_id == pending.turn_id {
            saved.rows
        } else {
            Vec::new()
        })
    }
}

// Hash structured fields directly into the digest, including local media.
// A copied, moved, edited or reclassified row is not the original receipt.
pub(super) fn fingerprint(
    scope: &[u8; 32],
    anchor: &Anchor,
    session: &Session,
    start: usize,
    index: usize,
) -> Result<[u8; 32]> {
    let row = session.messages.get(index).context(UNVERIFIED)?;
    ensure!(
        index > start && row.role == Role::User && !row.has_context_display_role(),
        UNVERIFIED
    );
    let mut hash = Sha256::new();
    serde_json::to_writer(
        &mut hash,
        &(
            "desktop.interleave.v1",
            scope,
            &anchor.turn_id,
            &anchor.message_id,
            index - start,
            &session.messages[index - 1].id,
            &row.id,
            row.display_role,
            &row.content,
        ),
    )?;
    Ok(hash.finalize().into())
}

impl Tracking {
    pub(crate) fn record_interleave(&self, session: &Session, display_role: Option<&str>) {
        if matches!(display_role, Some("user" | "jarvis_user"))
            && let Some(input) = &self.0
            && input.record_interleave(session).is_err()
        {
            // Do not lose the injected row. A missing proof blocks recovery,
            // not the original stream or the normal final reply checkpoint.
            crate::logging::warn("Could not witness a hosted interleave for reconnect");
        }
    }
}

impl LocalInput {
    fn record_interleave(&self, session: &Session) -> Result<()> {
        let mut current = self.interleaves.lock().unwrap_or_else(|e| e.into_inner());
        let receipts = current.as_mut().context(UNVERIFIED)?;
        let cursor = Cursor::load(&self.session, self.before.scope)?;
        let anchor = cursor.pending.as_ref().context(UNVERIFIED)?;
        ensure!(
            self.session == session.id
                && cursor.in_current_scope(&self.session)
                && writable(session)
                && anchor.turn_id == receipts.turn_id
                && anchor.message_id == self.message
                && cursor.head == self.before.head,
            UNVERIFIED
        );
        let start = anchor.position(session)?;
        let row = fingerprint(
            &cursor.scope,
            anchor,
            session,
            start,
            session.messages.len() - 1,
        )?;
        receipts.rows.push(row);
        crate::storage::write_json_secret(&Receipts::path(&self.session)?, receipts)
    }
}
