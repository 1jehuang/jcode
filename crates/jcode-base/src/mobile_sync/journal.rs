//! A small, process-local checkpoint for large transcripts. Only the normal
//! loader can seed it. Reuse it for a strictly appended journal if the same
//! snapshot and journal prefix are still present and durable progress exactly
//! matches the checkpoint. A miss always falls back to Session::load_from_path.
use super::*;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::collections::{VecDeque, hash_map::DefaultHasher};
use std::io::Read;

const MIN_SNAPSHOT_BYTES: u64 = 1024 * 1024;
const MAX_JOURNAL_BYTES: u64 = 512 * 1024;
const MAX_MESSAGES: usize = 64 * 1024;
const MAX_CURSORS: usize = 8;

#[derive(Default)]
pub(super) struct Cache(VecDeque<(String, Cursor)>);

impl Cache {
    pub(super) fn take(&mut self, id: &str) -> Option<Cursor> {
        let position = self.0.iter().position(|(key, _)| key == id)?;
        self.0.remove(position).map(|(_, cursor)| cursor)
    }

    pub(super) fn remember(&mut self, id: &str, cursor: Option<Cursor>) {
        if let Some(cursor) = cursor {
            while self.0.len() >= MAX_CURSORS {
                self.0.pop_front();
            }
            self.0.push_back((id.to_owned(), cursor));
        }
    }
}

// The snapshot can be atomically replaced with a same-size/same-mtime file.
// Also check inode and change time. Without those checks use the full loader.
#[cfg(unix)]
fn identity(path: &Path) -> Option<[u64; 4]> {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = path.metadata() else {
        return None;
    };
    (meta.is_file() && meta.len() >= MIN_SNAPSHOT_BYTES).then(|| {
        [
            meta.dev(),
            meta.ino(),
            meta.ctime() as u64,
            meta.ctime_nsec() as u64,
        ]
    })
}

#[cfg(not(unix))]
fn identity(_: &Path) -> Option<[u64; 4]> {
    None
}

fn journal_bytes(path: &Path, len: u64) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    if len > MAX_JOURNAL_BYTES {
        return None;
    }
    let Ok(file) = std::fs::File::open(crate::session::session_journal_path_from_snapshot(path))
    else {
        return None;
    };
    let mut bytes = Vec::with_capacity(len as usize);
    if file.take(len + 1).read_to_end(&mut bytes).is_err() {
        crate::logging::debug("Mobile journal read failed, falling back to the session loader");
        return None;
    }
    (bytes.len() == len as usize && bytes.ends_with(b"\n")).then_some(bytes)
}

fn id_digest(id: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

// No message text, paths, titles, prompts, tool inputs or images are cached.
// A digest collision in the ID set merely forces a canonical reload.
#[cfg_attr(test, derive(Clone))]
pub(super) struct Cursor {
    identity: [u64; 4],
    revision: [u64; 4],
    journal_digest: [u8; 32],
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    ids: Vec<u64>,
    wire: DefaultHasher,
}

#[derive(Deserialize)]
struct Entry {
    meta: Metadata,
    #[serde(default)]
    append_messages: Vec<crate::session::StoredMessage>,
}

// Every save writes a complete metadata record. Require the non-optional
// fields, notably is_debug. If title is null, backfilling it can require an
// old prompt, so deliberately fall back to the normal loader in that case.
#[derive(Deserialize)]
struct Metadata {
    title: String,
    custom_title: Option<String>,
    updated_at: DateTime<Utc>,
    model: Option<String>,
    working_dir: Option<String>,
    #[serde(rename = "is_canary")]
    _is_canary: bool,
    #[serde(rename = "status")]
    _status: crate::session::SessionStatus,
    is_debug: bool,
    saved: bool,
    save_label: Option<String>,
}

pub(super) struct Prepared {
    pub session: Session,
    pub messages: Vec<WireMessage>,
    pub uploaded: usize,
    pub fingerprint: u64,
    pub cursor: Option<Cursor>,
}

impl Cursor {
    fn advance(
        mut self,
        path: &Path,
        id: &str,
        revision: [u64; 4],
        progress: &SessionProgress,
    ) -> Option<Prepared> {
        if progress.wire_version != WIRE_VERSION
            || progress.revision != Some(self.revision)
            || progress.fingerprint != Some(self.wire.finish())
            || progress.uploaded != self.ids.len()
            || revision[..2] != self.revision[..2]
            || revision[3] <= self.revision[3]
            || identity(path)? != self.identity
        {
            return None;
        }
        let bytes = journal_bytes(path, revision[3])?;
        let (prefix, tail) = bytes.split_at(self.revision[3] as usize);
        if Sha256::digest(prefix)[..] != self.journal_digest {
            return None;
        }
        let mut appended = Vec::new();
        let mut latest = None;
        for line in tail.strip_suffix(b"\n")?.split(|byte| *byte == b'\n') {
            let Ok(entry) = serde_json::from_slice::<Entry>(line) else {
                crate::logging::debug("Mobile journal needs a full reload after an invalid entry");
                return None;
            };
            // Stale or duplicate entries, torn writes and image decay require
            // the canonical loader's repair, dedupe and visibility policies.
            if entry.meta.is_debug || entry.meta.updated_at <= self.updated_at {
                return None;
            }
            self.updated_at = entry.meta.updated_at;
            latest = Some(entry.meta);
            for message in entry.append_messages {
                if self.ids.len() == MAX_MESSAGES
                    || message
                        .content
                        .iter()
                        .any(|block| matches!(block, ContentBlock::Image { .. }))
                {
                    return None;
                }
                self.ids.push(id_digest(&message.id));
                appended.push(message);
            }
        }
        if !appended.is_empty() {
            self.ids.sort_unstable();
            if self.ids.windows(2).any(|pair| pair[0] == pair[1]) {
                return None;
            }
        }
        if session_revision(path) != revision || identity(path)? != self.identity {
            return None;
        }
        let meta = latest?;
        let mut session = Session::create_with_id(id.to_owned(), None, Some(meta.title));
        session.is_debug = meta.is_debug;
        session.created_at = self.created_at;
        session.updated_at = meta.updated_at;
        session.custom_title = meta.custom_title;
        session.model = meta.model;
        session.working_dir = meta.working_dir;
        session.saved = meta.saved;
        session.save_label = meta.save_label;
        session.messages = appended;
        let mut messages = wire_messages(&session, 0);
        for message in &mut messages {
            message.seq += progress.uploaded;
            message.hash(&mut self.wire);
        }
        self.revision = revision;
        self.journal_digest = Sha256::digest(bytes).into();
        let external = incremental_cache::external_images(&messages);
        Some(Prepared {
            session,
            messages,
            uploaded: self.ids.len(),
            fingerprint: self.wire.finish(),
            cursor: (!external).then_some(self),
        })
    }
}

pub(super) fn prepare(
    path: &Path,
    id: &str,
    revision: [u64; 4],
    progress: &SessionProgress,
    cursor: Option<Cursor>,
) -> Result<Option<Prepared>> {
    if let Some(cursor) = cursor
        && let Some(prepared) = cursor.advance(path, id, revision, progress)
    {
        return Ok(Some(prepared));
    }
    let prior = identity(path);
    let session = Session::load_from_path(path)?;
    if session.is_debug || session.messages.is_empty() {
        return Ok(None);
    }
    let rendered = incremental_cache::render(&session, progress);
    let uploaded = session.messages.len();
    let fingerprint = rendered.wire.finish();
    // The delta can be empty on a rename, and the stored count includes
    // hidden context. Check the full wire fingerprint before seeding a
    // cursor, so append-only updates always start from visible history.
    if rendered.messages.is_empty() && fingerprint == DefaultHasher::new().finish() {
        return Ok(None);
    }
    let cursor = prior.and_then(|stamp| {
        if session.id != id || uploaded > MAX_MESSAGES || rendered.external_images {
            return None;
        }
        let bytes = journal_bytes(path, revision[3])?;
        if session_revision(path) != revision || identity(path)? != stamp {
            return None;
        }
        let mut ids: Vec<_> = session.messages.iter().map(|m| id_digest(&m.id)).collect();
        ids.sort_unstable();
        Some(Cursor {
            identity: stamp,
            revision,
            journal_digest: Sha256::digest(bytes).into(),
            created_at: session.created_at,
            updated_at: session.updated_at,
            ids,
            wire: rendered.wire,
        })
    });
    Ok(Some(Prepared {
        session,
        messages: rendered.messages,
        uploaded,
        fingerprint,
        cursor,
    }))
}

#[cfg(all(unix, test))]
#[path = "journal_tests.rs"]
mod tests;
