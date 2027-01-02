//! A small, process-local checkpoint for large transcripts. Only a verified
//! read can seed it. Reuse it for sidecars and strictly appended journals
//! when the snapshot, journal prefix and acknowledged wire history still match.
//! A miss always falls back to Session::load_from_path.
use super::*;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::collections::{VecDeque, hash_map::DefaultHasher};
use std::io::Read;

#[path = "snapshot_projection.rs"]
mod projection;

const MIN_SNAPSHOT_BYTES: u64 = 1024 * 1024;
// The writer checks its 512 KiB watermark *after* appending a complete
// record. Leave bounded room for that last write while it builds the next
// snapshot. The cursor retains the digest, never this temporary buffer.
const MAX_JOURNAL_BYTES: u64 = 1024 * 1024;
// Pool the old eight 64K-ID allowances. A single long conversation crossing
// 65,536 rows must not make every subsequent save reload a multi-hundred-MiB
// snapshot. Charge spare slots too, and leave room for at least one peer.
const MAX_CACHED_IDS: usize = 4 * 1024 * 1024 / size_of::<u64>();
const MAX_MESSAGES: usize = MAX_CACHED_IDS / 2;
const MAX_CURSORS: usize = 32;

#[derive(Default)]
pub(super) struct Cache(VecDeque<(String, Cursor)>);

impl Cache {
    pub(super) fn take(&mut self, id: &str) -> Option<Cursor> {
        let position = self.0.iter().position(|(key, _)| key == id)?;
        self.0.remove(position).map(|(_, cursor)| cursor)
    }

    pub(super) fn remember(&mut self, id: &str, cursor: Option<Cursor>) {
        if let Some(cursor) = cursor {
            let mut slots =
                cursor.ids.capacity() + self.0.iter().map(|(_, c)| c.ids.capacity()).sum::<usize>();
            while self.0.len() >= MAX_CURSORS || slots > MAX_CACHED_IDS {
                let Some((_, old)) = self.0.pop_front() else {
                    return;
                };
                slots -= old.ids.capacity();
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
    let (bytes, grew) = journal_prefix(path, len)?;
    (!grew).then_some(bytes)
}

// A queued job may already be behind the writer at open time. Keep only
// the sampled, line-aligned prefix. Never replay it as a complete journal
// if another byte was observed.
fn journal_prefix(path: &Path, len: u64) -> Option<(Vec<u8>, bool)> {
    if len == 0 {
        return Some((Vec::new(), false));
    }
    if len > MAX_JOURNAL_BYTES {
        return None;
    }
    let Ok(mut file) =
        std::fs::File::open(crate::session::session_journal_path_from_snapshot(path))
    else {
        return None;
    };
    // Don't double the whole allocation to detect a single extra byte.
    let mut bytes = vec![0; len as usize];
    if file.read_exact(&mut bytes).is_err() {
        crate::logging::debug("Mobile journal read failed, falling back to the session loader");
        return None;
    }
    bytes.strip_suffix(b"\n")?;
    match file.read(&mut [0]) {
        Ok(n) => Some((bytes, n != 0)),
        Err(_) => None, // Growth is unknown. Reopen through the full loader.
    }
}

// Follow at most one complete extension, never a replacement. The caller
// still validates identity and revision after decoding and before publish.
fn follow_journal(
    path: &Path,
    revision: &mut [u64; 4],
    (prefix, grew): (Vec<u8>, bool),
) -> Option<Vec<u8>> {
    let observed = session_revision(path);
    if observed == *revision && !grew {
        return Some(prefix);
    }
    if observed[..2] != revision[..2] || observed[3] <= revision[3] {
        return None;
    }
    let bytes = journal_bytes(path, observed[3])?;
    if !bytes.starts_with(&prefix) {
        return None;
    }
    *revision = observed;
    Some(bytes)
}

// Older peers can sample the byte offset before loading a long snapshot,
// then actually upload more complete entries. Locate a candidate boundary
// only on that mismatch. IgnoredAny is zero-sized. Normal replay must still
// validate every record, ID and wire hash before skipping any messages.
fn ack_extension(bytes: &[u8], mut missing: usize) -> Option<usize> {
    #[derive(Deserialize)]
    struct Count {
        #[serde(default)]
        append_messages: Vec<serde::de::IgnoredAny>,
    }
    let mut end = 0;
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        let Ok(entry) = serde_json::from_slice::<Count>(line) else {
            return None;
        };
        missing = missing.checked_sub(entry.append_messages.len())?;
        end += line.len();
        if missing == 0 {
            return Some(end);
        }
    }
    None
}

fn id_digest(id: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

// Keep only bounded display metadata, not the session or its message payloads.
// A digest collision in the ID set merely forces a canonical reload.
#[cfg_attr(test, derive(Clone))]
pub(super) struct Cursor {
    identity: [u64; 4],
    pub(super) revision: [u64; 4],
    journal_digest: [u8; 32],
    created_at: DateTime<Utc>,
    meta: Box<Metadata>,
    ids: Vec<u64>,
    wire: DefaultHasher,
    tail: turn_notice::Tail,
}

#[derive(Deserialize)]
struct Entry {
    meta: Metadata,
    #[serde(default)]
    append_messages: Vec<crate::session::StoredMessage>,
    #[serde(default)]
    append_replay_events: Vec<crate::session::StoredReplayEvent>,
}

// Every save writes a complete metadata record. Require the non-optional
// fields, notably is_debug. If title is null, backfilling it can require an
// old prompt, so deliberately fall back to the normal loader in that case.
#[cfg_attr(test, derive(Clone))]
#[derive(Deserialize)]
struct Metadata {
    title: String,
    custom_title: Option<String>,
    updated_at: DateTime<Utc>,
    model: Option<String>,
    provider_key: Option<String>,
    runtime: Option<String>,
    route_api_method: Option<String>,
    #[serde(default)]
    allow_account_failover: bool,
    working_dir: Option<String>,
    #[serde(rename = "is_canary")]
    _is_canary: bool,
    #[serde(rename = "status")]
    _status: crate::session::SessionStatus,
    is_debug: bool,
    saved: bool,
    save_label: Option<String>,
}

impl Metadata {
    fn from_session(session: &Session) -> Option<Self> {
        let field = |s: &str| bounded_metadata(s).to_owned();
        Some(Self {
            title: field(session.title.as_deref()?.trim()),
            custom_title: session.custom_title.as_deref().map(str::trim).map(field),
            updated_at: session.updated_at,
            model: session.model.as_deref().map(field),
            // Route details are only needed while parsing a journal delta.
            // Retain the eligibility bit in Tail, never an account label.
            provider_key: None,
            runtime: None,
            route_api_method: None,
            allow_account_failover: false,
            working_dir: session.working_dir.as_deref().map(field),
            _is_canary: session.is_canary,
            // Require a valid status when parsing a record but never retain
            // an arbitrary error payload in the display metadata cache.
            _status: Default::default(),
            is_debug: session.is_debug,
            saved: session.saved,
            save_label: session.save_label.as_deref().map(str::trim).map(field),
        })
    }

    fn session(&self, id: &str, created_at: DateTime<Utc>) -> Session {
        let mut session = Session::create_with_id(id.to_owned(), None, Some(self.title.clone()));
        session.is_debug = self.is_debug;
        session.created_at = created_at;
        session.updated_at = self.updated_at;
        session.custom_title = self.custom_title.clone();
        session.model = self.model.clone();
        session.working_dir = self.working_dir.clone();
        session.saved = self.saved;
        session.save_label = self.save_label.clone();
        session
    }
}

pub(super) struct Prepared {
    pub session: Session,
    pub messages: Vec<WireMessage>,
    pub tail: turn_notice::Tail,
    pub loaded_snapshot: bool,
    pub uploaded: usize,
    pub fingerprint: u64,
    pub cursor: Option<Cursor>,
}

impl Cursor {
    fn advance(
        mut self,
        path: &Path,
        id: &str,
        mut revision: [u64; 4],
        progress: &SessionProgress,
    ) -> Option<Prepared> {
        let ack = progress.revision?;
        if progress.wire_version != WIRE_VERSION
            || ack[..2] != self.revision[..2]
            || revision[..2] != self.revision[..2]
            || !(self.revision[3]..=revision[3]).contains(&ack[3])
            || (ack[3] == self.revision[3] && ack != self.revision)
            || (ack[3] == revision[3] && ack != revision)
            || identity(path)? != self.identity
        {
            return None;
        }
        let bytes = match journal_prefix(path, revision[3])? {
            (bytes, false) => bytes,
            prefix => follow_journal(path, &mut revision, prefix)?,
        };
        let (prefix, tail) = bytes.split_at(self.revision[3] as usize);
        if Sha256::digest(prefix)[..] != self.journal_digest {
            return None;
        }
        // Another daemon may have already uploaded part or all of the tail.
        // Rebuild that exact prefix before trusting its count and fingerprint.
        // This also handles a plan refresh with no new messages at all.
        let (confirmed, mut pending) = tail.split_at((ack[3] - self.revision[3]) as usize);
        let mut peer_messages = if confirmed.is_empty() {
            Vec::new()
        } else {
            self.replay(id, confirmed)?.0.messages
        };
        if progress.uploaded > self.ids.len() {
            let len = ack_extension(pending, progress.uploaded - self.ids.len())?;
            let (extra, rest) = pending.split_at(len);
            peer_messages.append(&mut self.replay(id, extra)?.0.messages);
            pending = rest;
        }
        if progress.uploaded != self.ids.len() || progress.fingerprint != Some(self.wire.finish()) {
            return None;
        }
        let (mut session, messages) = self.replay(id, pending)?;
        if !peer_messages.is_empty() {
            // Git receipts consume the entire locally observed suffix, while
            // the HTTP payload starts strictly after the peer's ACK.
            peer_messages.append(&mut session.messages);
            session.messages = peer_messages;
        }
        if session_revision(path) != revision || identity(path)? != self.identity {
            return None;
        }
        self.revision = revision;
        self.journal_digest = Sha256::digest(bytes).into();
        Some(Prepared {
            session,
            messages,
            tail: self.tail,
            loaded_snapshot: false,
            uploaded: self.ids.len(),
            fingerprint: self.wire.finish(),
            cursor: Some(self),
        })
    }

    fn replay(&mut self, id: &str, tail: &[u8]) -> Option<(Session, Vec<WireMessage>)> {
        if tail.is_empty() {
            return Some((self.meta.session(id, self.created_at), Vec::new()));
        }
        let offset = self.ids.len();
        let mut appended = Vec::new();
        for line in tail.strip_suffix(b"\n")?.split(|byte| *byte == b'\n') {
            let Ok(entry) = serde_json::from_slice::<Entry>(line) else {
                crate::logging::debug("Mobile journal needs a full reload after an invalid entry");
                return None;
            };
            // Stale or duplicate entries, torn writes and image decay require
            // the canonical loader's repair, dedupe and visibility policies.
            if entry.meta.is_debug || entry.meta.updated_at <= self.meta.updated_at {
                return None;
            }
            *self.meta = entry.meta;
            self.tail.replay(&entry.append_replay_events);
            let additional = entry.append_messages.len();
            let remaining = MAX_MESSAGES - self.ids.len();
            if additional > remaining {
                return None;
            }
            if self.ids.capacity() - self.ids.len() < additional {
                self.ids.reserve_exact(additional.max(256).min(remaining));
            }
            for message in entry.append_messages {
                if message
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
        let mut session = self.meta.session(id, self.created_at);
        session.provider_key = self.meta.provider_key.take();
        session.runtime = self.meta.runtime.take();
        session.route_api_method = self.meta.route_api_method.take();
        session.allow_account_failover = self.meta.allow_account_failover;
        self.tail.pinned = pinned_hosted_subscription(&session);
        *self.meta = Metadata::from_session(&session)?;
        session.messages = appended;
        let messages: Vec<_> = wire_payload::wire_range(&session.messages, offset).collect();
        if incremental_cache::external_images(&messages) {
            return None;
        }
        for message in &messages {
            message.hash(&mut self.wire);
            self.tail
                .observe(message, session.messages[message.seq - offset].timestamp);
        }
        Some((session, messages))
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static SNAPSHOT_LOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
    if let Some(prepared) = projection::prepare(path, id, revision, progress) {
        return Ok(Some(prepared));
    }
    let prior = identity(path);
    #[cfg(test)]
    SNAPSHOT_LOADS.set(SNAPSHOT_LOADS.get() + 1);
    let session = Session::load_from_path(path)?;
    // A new phone session can be truly empty or contain only the daemon's
    // hidden initialization/fork notice. Use the normal metadata-only upload,
    // retry and opt-out paths. Never publish an unrelated blank panel.
    let include_empty = session.created_from_phone && session.id == id;
    if session.is_debug || (session.messages.is_empty() && !include_empty) {
        return Ok(None);
    }
    let rendered = incremental_cache::render(&session, progress);
    let uploaded = session.messages.len();
    let fingerprint = rendered.wire.finish();
    // The delta can be empty on a rename, and the stored count includes
    // hidden context. Check the full wire fingerprint before seeding a
    // cursor, so append-only updates always start from visible history.
    if !include_empty
        && rendered.messages.is_empty()
        && fingerprint == DefaultHasher::new().finish()
    {
        return Ok(None);
    }
    // Replay events can change without modifying any source message. Resolve
    // them after prefix verification, even on a warm wire-cache hit.
    let mut tail = rendered.tail;
    tail.pinned = pinned_hosted_subscription(&session);
    tail.replay(&session.replay_events);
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
            meta: Box::new(Metadata::from_session(&session)?),
            ids,
            wire: rendered.wire,
            tail,
        })
    });
    Ok(Some(Prepared {
        session,
        messages: rendered.messages,
        tail,
        loaded_snapshot: true,
        uploaded,
        fingerprint,
        cursor,
    }))
}

#[cfg(all(unix, test))]
#[path = "journal_tests.rs"]
mod tests;
