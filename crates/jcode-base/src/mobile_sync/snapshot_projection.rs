//! Verify an acknowledged prefix without constructing another resident
//! transcript. This is only for large checkpoint misses. No derived state is
//! published until all rows, the full envelope, and the journal validate.
use super::*;
use crate::session::StoredMessage;

const RECENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_SUFFIX_ROWS: usize = 2048;

pub(super) fn prepare(
    path: &Path,
    id: &str,
    mut revision: [u64; 4],
    progress: &SessionProgress,
) -> Option<Prepared> {
    if progress.wire_version != WIRE_VERSION || !(1..=MAX_MESSAGES).contains(&progress.uploaded) {
        return None;
    }
    let confirmed = progress.fingerprint?;
    let stamp = identity(path)?;
    let prefix = journal_bytes(path, revision[3])?;
    let read_journal = || {
        let observed = session_revision(path);
        if observed == revision {
            return Some(prefix);
        }
        // A concurrent writer may have appended while we decoded the
        // snapshot. Follow one complete extension, never a replacement.
        if observed[..2] != revision[..2] || observed[3] <= revision[3] {
            return None;
        }
        let bytes = journal_bytes(path, observed[3])?;
        if !bytes.starts_with(&prefix) {
            return None;
        }
        revision = observed;
        Some(bytes)
    };
    let mut ids = Vec::with_capacity(progress.uploaded);
    let mut wire = DefaultHasher::new();
    let mut tail = turn_notice::Tail::default();
    let mut messages = Vec::new();
    // A full load replaces Git evidence, including pending calls which may
    // precede the ACK. Preserve exactly its last observation window, not just
    // newly uploaded rows. Never retain the whole conversation for it.
    let mut recent = VecDeque::<StoredMessage>::new();
    let mut budget = RECENT_BYTES;
    let (mut session, bytes) = Session::visit_mobile_snapshot(path, read_journal, |row| {
        let seq = ids.len();
        // Image decay is a whole-transcript operation. Use the normal reader
        // for those rows, old backups, or a first upload / large replay.
        if seq >= MAX_MESSAGES
            || seq >= progress.uploaded + MAX_SUFFIX_ROWS
            || row
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Image { .. }))
        {
            return None;
        }
        if ids.len() == ids.capacity() {
            ids.reserve_exact(256.min(MAX_MESSAGES - seq));
        }
        ids.push(id_digest(&row.id));
        if let Some(rendered) = wire_payload::projected_row(&row, seq)? {
            rendered.hash(&mut wire);
            tail.observe(&rendered, row.timestamp);
            if seq >= progress.uploaded {
                messages.push(rendered);
            }
        }
        if ids.len() == progress.uploaded && wire.finish() != confirmed {
            return None;
        }
        if seq >= progress.uploaded.saturating_sub(commits::OBSERVATION_ROWS) {
            if recent.len() == commits::OBSERVATION_ROWS {
                budget += recent.pop_front()?.content.serialized_json_bytes();
            }
            budget = budget.checked_sub(row.content.serialized_json_bytes())?;
            recent.push_back(row);
        }
        Some(())
    })?;
    let uploaded = ids.len();
    if uploaded < progress.uploaded
        || session.id != id
        || session.is_debug
        || session_revision(path) != revision
        || identity(path)? != stamp
        || journal_bytes(path, revision[3])? != bytes
    {
        return None;
    }
    // A duplicate (or even a digest collision) requires canonical dedupe.
    ids.sort_unstable();
    if ids.windows(2).any(|pair| pair[0] == pair[1]) {
        return None;
    }
    let fingerprint = wire.finish();
    if !session.created_from_phone
        && messages.is_empty()
        && fingerprint == DefaultHasher::new().finish()
    {
        return None;
    }
    tail.pinned = pinned_hosted_subscription(&session);
    tail.replay(&session.replay_events);
    let cursor = Cursor {
        identity: stamp,
        revision,
        journal_digest: Sha256::digest(&bytes).into(),
        created_at: session.created_at,
        meta: Box::new(Metadata::from_session(&session)?),
        ids,
        wire,
        tail,
    };
    session.strip_transcript_for_remote_client();
    session.messages = recent.into();
    Some(Prepared {
        session,
        messages,
        tail,
        loaded_snapshot: true,
        uploaded,
        fingerprint,
        cursor: Some(cursor),
    })
}
