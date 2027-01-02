use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

use crate::recent_session_index::{self, RecentSessionMetadata};

pub(super) const PAGE_SIZE: usize = 50;

/// Upper bound on unindexed snapshots resolved per `session/list` request.
/// The fallback exists for pre-index installs and broken indexes; a healthy
/// store resolves a handful per call, but an old install with thousands of
/// large transcripts would otherwise re-read all of them on every page
/// request. A truncated scan serves empty pages with a next cursor until the
/// store is fully resolved, so no session is hidden by the bound.
pub(super) const SCAN_LIMIT: usize = 256;

pub(super) struct ListedSession {
    pub session_id: String,
    pub working_dir: String,
    pub title: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// One `session/list` response body built from the request params.
///
/// Returns `Err` for a non-absolute `cwd`, an unknown `origin`, or a
/// malformed `cursor`; the handler maps all of them onto the JSON-RPC
/// invalid-params error.
pub(super) fn session_list_result(params: &Value) -> Result<Value> {
    let cwd = params.get("cwd").and_then(Value::as_str);
    if let Some(cwd) = cwd
        && !std::path::Path::new(cwd).is_absolute()
    {
        anyhow::bail!("session/list requires an absolute cwd");
    }
    let origin = match params.get("origin").and_then(Value::as_str) {
        Some("acp") => OriginFilter::Acp,
        Some(other) => {
            anyhow::bail!("unknown session/list origin: {other} (supported: acp)")
        }
        None => OriginFilter::Any,
    };
    let cursor = params.get("cursor").and_then(Value::as_str);
    let (sessions, next_cursor) = session_list_page(cwd, origin, cursor)?;
    let mut result = json!({ "sessions": sessions });
    if let Some(next_cursor) = next_cursor {
        result["nextCursor"] = json!(next_cursor);
    }
    Ok(result)
}

/// Which session origins `session/list` reports.
#[derive(Clone, Copy, PartialEq)]
enum OriginFilter {
    /// Every non-internal session.
    Any,
    /// Only sessions whose saved origin marker is "acp".
    Acp,
}

impl OriginFilter {
    fn matches(self, client_instance_id: Option<&str>) -> bool {
        match self {
            Self::Any => true,
            Self::Acp => client_instance_id == Some("acp"),
        }
    }
}

/// One `session/list` page: newest-first sessions plus the cursor for the
/// next page when more remain.
///
/// The cursor is a pure offset into the sorted list, so the list must be
/// complete before any session is emitted: a page sliced from a truncated
/// scan would never be a prefix of the final list, and later offsets would
/// repeat or drop entries. While the bounded scan still has unresolved
/// snapshots, the page is empty and the cursor (same offset) tells the
/// client to keep paging; each request resolves at most SCAN_LIMIT more, so
/// the client's paging amortizes the legacy-store migration and pages are
/// then sliced from the stable complete list.
fn session_list_page(
    cwd_filter: Option<&str>,
    origin: OriginFilter,
    cursor: Option<&str>,
) -> Result<(Vec<Value>, Option<String>)> {
    let offset = match cursor {
        Some(cursor) => decode_cursor(cursor)?,
        None => 0,
    };
    let (sessions, scan_truncated) = list_sessions(cwd_filter, origin)?;
    if scan_truncated {
        return Ok((Vec::new(), Some(encode_cursor(offset))));
    }
    let page = sessions
        .iter()
        .skip(offset)
        .take(PAGE_SIZE)
        .map(session_info_json)
        .collect::<Vec<_>>();
    let next_cursor =
        (offset + page.len() < sessions.len()).then(|| encode_cursor(offset + page.len()));
    Ok((page, next_cursor))
}

/// Persisted sessions, newest first.
///
/// The recent-session SQLite index is the primary source (the runtime
/// maintains it beside persistence), but it can miss sessions written by
/// older builds or pre-index installs, so unindexed records are resolved
/// from their persisted snapshots.
/// Returns the list plus whether the unindexed scan stopped early at
/// `SCAN_LIMIT`, which the caller turns into an empty page with a next
/// cursor so paging completes the scan before any session is emitted.
fn list_sessions(
    cwd_filter: Option<&str>,
    origin: OriginFilter,
) -> Result<(Vec<ListedSession>, bool)> {
    let mut sessions: Vec<ListedSession> = Vec::new();
    let mut indexed: std::collections::HashSet<String> = Default::default();

    // The index can be missing or corrupt (pre-index installs, a broken
    // sqlite file); the snapshot scan below still finds those sessions, so
    // a bad index degrades to a full scan instead of failing the request.
    for entry in recent_session_index::recent(usize::MAX).unwrap_or_default() {
        let RecentSessionMetadata {
            ref session_id,
            ref working_dir,
            ref updated_at_ms,
            ref last_active_at_ms,
            ..
        } = entry;
        let Some(working_dir) = working_dir.as_deref() else {
            continue;
        };
        // Track every index-covered ID, even ones the cwd filter skips:
        // the snapshot scan must not reread their snapshots and journals,
        // which can be hundreds of MB for unrelated projects.
        indexed.insert(session_id.clone());
        // The index is recency-ordered, not grouped by working dir, so
        // non-matches are skipped without ending the scan.
        if cwd_filter.is_some_and(|filter| filter != working_dir) {
            continue;
        }
        if !origin.matches(entry.client_instance_id.as_deref()) {
            continue;
        }
        if !crate::session::session_exists(session_id) {
            continue;
        }
        // Spawned children (subagents, forks-in-progress) are announced via
        // subagent updates, not listed as top-level sessions the client can
        // load; the internal-session marker is the authoritative flag for
        // those live workers. Debug/test sessions carry is_debug in the
        // index and must never list, even after close removes the runtime
        // internal marker. Rows indexed before the is_debug column existed
        // still carry the default until the background migration verifies
        // them, so distrust an unverified flag and check the snapshot
        // header instead of surfacing old debug sessions.
        let snapshot_flags_debug = if entry.is_debug_verified {
            entry.is_debug
        } else {
            crate::session::session_path(session_id)
                .ok()
                .and_then(|path| read_session_header(&path))
                .is_some_and(|header| header.internal)
        };
        if crate::storage::session_is_internal(session_id) || snapshot_flags_debug {
            continue;
        }
        let updated_at_ms = last_active_at_ms
            .or(Some(*updated_at_ms))
            .unwrap_or_default();
        sessions.push(ListedSession {
            session_id: session_id.clone(),
            working_dir: working_dir.to_string(),
            title: entry.display_title().map(str::to_string),
            updated_at: DateTime::from_timestamp_millis(updated_at_ms)
                .unwrap_or(DateTime::UNIX_EPOCH),
        });
    }

    let (mut scanned_sessions, scan_truncated) = scan_session_store(cwd_filter, origin, &indexed)?;
    for session in scanned_sessions.drain(..) {
        if !indexed.contains(&session.session_id) {
            sessions.push(session);
        }
    }

    sessions.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then(a.session_id.cmp(&b.session_id))
    });
    Ok((sessions, scan_truncated))
}

/// Persisted sessions not covered by the recent-session index, read from
/// `sessions/session_*.json` without parsing message payloads: the fields we
/// need live in the snapshot header, and records can be hundreds of MB.
///
/// The resolved metadata cache stores entries unfiltered: the cwd filter and
/// origin filter are request-scoped, so caching a filtered result would leak
/// one request's filters into every later one (a session hidden for project A
/// must still appear for project B). Both filters are applied here, on every
/// request, against the cached metadata.
fn scan_session_store(
    cwd_filter: Option<&str>,
    origin: OriginFilter,
    indexed_ids: &std::collections::HashSet<String>,
) -> Result<(Vec<ListedSession>, bool)> {
    let dir = crate::storage::jcode_dir()?.join("sessions");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok((Vec::new(), false));
    };
    let mut sessions = Vec::new();
    // Unindexed transcripts are the exception, not the rule: resolve at
    // most SCAN_LIMIT new snapshots per request so a legacy store with
    // thousands of large snapshots cannot block the adapter on one page
    // request. Resolved metadata is cached process-wide keyed by the
    // snapshot+journal revision, and the caller keeps paging (empty pages,
    // same cursor) until the scan completes, so every session is reachable
    // and offsets stay stable once real pages start.
    let mut scanned = 0usize;
    let mut truncated = false;
    // `read_dir` order is filesystem-dependent, so sort by file name for a
    // deterministic order across calls; otherwise the bound can stop the
    // scan at a different subset on every request.
    let mut entries: Vec<std::fs::DirEntry> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if !path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            continue;
        }
        // Indexed sessions were resolved above; reopening their snapshots
        // here would reread megabytes per page just to discard the result.
        if indexed_ids.contains(stem) {
            continue;
        }
        // is_debug snapshots miss spawned workers; the runtime
        // internal_pids marker is the authoritative skip signal, matching
        // the indexed path above.
        if crate::storage::session_is_internal(stem) {
            continue;
        }
        let metadata = entry.metadata().ok();
        let revision = session_store_revision(&path, metadata.as_ref());
        let Some(cached) = unindexed_session_store_cache().get(stem, revision) else {
            // Not cached for this revision: resolve at most SCAN_LIMIT new
            // snapshots this request; entries past the bound are reached by
            // the caller's next page, which resolves the next batch from
            // the cache-warm prefix.
            if scanned >= SCAN_LIMIT {
                truncated = true;
                crate::logging::info(
                    "session/list scan stopped at SCAN_LIMIT unresolved snapshots; paging resumes the scan",
                );
                break;
            }
            scanned += 1;
            let listed = scan_store_entry(&path, metadata.as_ref());
            unindexed_session_store_cache().put(stem, revision, listed.clone());
            if let Some(listed) = listed
                && matches_request(&listed, cwd_filter, origin)
            {
                sessions.push(ListedSession {
                    session_id: stem.to_string(),
                    working_dir: listed.working_dir,
                    title: listed.title,
                    updated_at: listed.updated_at,
                });
            }
            continue;
        };
        if let Some(listed) = cached
            && matches_request(&listed, cwd_filter, origin)
        {
            sessions.push(ListedSession {
                session_id: stem.to_string(),
                working_dir: listed.working_dir,
                title: listed.title,
                updated_at: listed.updated_at,
            });
        }
    }
    Ok((sessions, truncated))
}

/// Whether cached, unfiltered metadata satisfies one request's filters.
fn matches_request(
    listed: &UnindexedSession,
    cwd_filter: Option<&str>,
    origin: OriginFilter,
) -> bool {
    cwd_filter.is_none_or(|filter| filter == listed.working_dir)
        && origin.matches(listed.client_instance_id.as_deref())
}

/// The cache only needs to know whether a snapshot or its journal changed
/// since its metadata was resolved; mtime+len of both files is enough and
/// avoids rereading unchanged transcripts.
fn session_store_revision(
    path: &std::path::Path,
    metadata: Option<&std::fs::Metadata>,
) -> Option<(u64, u64, u64, u64)> {
    fn stamp(metadata: Option<&std::fs::Metadata>) -> (u64, u64) {
        let Some(metadata) = metadata else {
            return (0, 0);
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
            .unwrap_or(0);
        (modified, metadata.len())
    }
    let (snapshot_time, snapshot_len) = stamp(metadata);
    let journal = crate::session::session_journal_path_from_snapshot(path);
    let (journal_time, journal_len) = stamp(std::fs::metadata(&journal).ok().as_ref());
    Some((snapshot_time, snapshot_len, journal_time, journal_len))
}

/// Process-wide cache of resolved unindexed snapshot metadata, keyed by id
/// and revision, so `session/list` pages do not rescan a legacy store from
/// the beginning on every request.
struct UnindexedStoreCache {
    entries:
        std::sync::Mutex<HashMap<String, (Option<(u64, u64, u64, u64)>, Option<UnindexedSession>)>>,
}

impl UnindexedStoreCache {
    fn get(
        &self,
        id: &str,
        revision: Option<(u64, u64, u64, u64)>,
    ) -> Option<Option<UnindexedSession>> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match entries.get(id) {
            Some((cached_revision, listed)) if *cached_revision == revision => Some(listed.clone()),
            _ => None,
        }
    }

    fn put(
        &self,
        id: &str,
        revision: Option<(u64, u64, u64, u64)>,
        listed: Option<UnindexedSession>,
    ) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), (revision, listed));
    }
}

static UNINDEXED_STORE_CACHE: std::sync::OnceLock<UnindexedStoreCache> = std::sync::OnceLock::new();

fn unindexed_session_store_cache() -> &'static UnindexedStoreCache {
    UNINDEXED_STORE_CACHE.get_or_init(|| UnindexedStoreCache {
        entries: Default::default(),
    })
}

#[derive(Clone)]
struct UnindexedSession {
    working_dir: String,
    title: Option<String>,
    updated_at: DateTime<Utc>,
    /// Saved origin marker, e.g. "acp" for adapter-created sessions.
    client_instance_id: Option<String>,
}

/// Resolve one snapshot-file entry into listing metadata. `None` means the
/// entry is not a listable session (internal, debug, or unreadable), and the
/// result is cached so later pages do not reread it. The cwd and origin
/// filters are deliberately NOT applied here: the cache is shared across
/// requests with different filters, so it stores unfiltered metadata and
/// each request filters for itself.
fn scan_store_entry(
    path: &std::path::Path,
    metadata: Option<&std::fs::Metadata>,
) -> Option<UnindexedSession> {
    let snapshot_header = read_session_header(path)?;
    let header = apply_journal_header(path, snapshot_header);
    if header.internal {
        return None;
    }
    // A `parent_id` alone does not mean internal: user-facing forks
    // (`session/fork`) copy a saved parent, while spawned workers are
    // flagged by the runtime `internal_pids` marker, which is the
    // authoritative signal and was already checked above.
    let updated_at = header.updated_at.unwrap_or_else(|| {
        metadata
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|duration| DateTime::from_timestamp_millis(duration.as_millis() as i64))
            .unwrap_or(DateTime::UNIX_EPOCH)
    });
    Some(UnindexedSession {
        working_dir: header.working_dir,
        title: header.title,
        updated_at,
        client_instance_id: header.client_instance_id,
    })
}

struct SessionHeader {
    working_dir: String,
    title: Option<String>,
    /// Debug/test sessions, which `session/list` must not report as
    /// top-level loadable sessions. A `parent_id` alone is not enough:
    /// user-created forks also carry one.
    internal: bool,
    updated_at: Option<DateTime<Utc>>,
    /// Saved origin marker, e.g. "acp" for adapter-created sessions.
    client_instance_id: Option<String>,
}

/// Top-level string fields of a session snapshot, read by skipping nested
/// values so megabyte `messages` arrays do not hide header fields or leak a
/// matching key from inside a saved tool call (e.g. `session_search`).
fn read_session_header(path: &std::path::Path) -> Option<SessionHeader> {
    let file = std::fs::File::open(path).ok()?;
    let mut de = serde_json::Deserializer::from_reader(std::io::BufReader::new(file));
    use serde::Deserializer as _;
    de.deserialize_map(HeaderVisitor).ok()
}

struct HeaderVisitor;

impl<'de> serde::de::Visitor<'de> for HeaderVisitor {
    type Value = SessionHeader;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a session snapshot object")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        use serde::de::IgnoredAny;
        let mut working_dir = None;
        let mut custom_title: Option<String> = None;
        let mut title: Option<String> = None;
        let mut internal = false;
        let mut updated_at = None;
        let mut client_instance_id = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "working_dir" => {
                    let dir: Option<String> = map.next_value()?;
                    if let Some(dir) = dir
                        && !dir.trim().is_empty()
                    {
                        working_dir = Some(dir);
                    }
                }
                "custom_title" => custom_title = map.next_value()?,
                "title" => title = map.next_value()?,
                "is_debug" => {
                    internal = map.next_value::<bool>().unwrap_or(false);
                }
                "updated_at" => updated_at = map.next_value()?,
                "client_instance_id" => client_instance_id = map.next_value()?,
                // Everything else (messages, replay_events, ...) is skipped
                // without parsing its structure.
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        let title = custom_title
            .or(title)
            .filter(|text| !text.trim().is_empty());
        Ok(SessionHeader {
            working_dir: working_dir
                .ok_or_else(|| serde::de::Error::missing_field("working_dir"))?,
            title,
            internal,
            updated_at,
            client_instance_id,
        })
    }
}

/// The journal is newer than its snapshot whenever it exists; its last meta
/// record carries the live title, working dir, and timestamps, so the scan
/// must not report stale snapshot mtime metadata for active sessions.
fn apply_journal_header(path: &std::path::Path, mut header: SessionHeader) -> SessionHeader {
    #[derive(Deserialize)]
    struct MetaOnly {
        title: Option<String>,
        custom_title: Option<String>,
        working_dir: Option<String>,
        updated_at: Option<DateTime<Utc>>,
        last_active_at: Option<DateTime<Utc>>,
        #[serde(default)]
        client_instance_id: Option<String>,
    }
    #[derive(Deserialize)]
    struct JournalLine {
        meta: Option<MetaOnly>,
    }
    let journal = crate::session::session_journal_path_from_snapshot(path);
    let Ok(file) = std::fs::File::open(journal) else {
        return header;
    };
    let mut meta: Option<MetaOnly> = None;
    use std::io::BufRead;
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        if let Ok(entry) = serde_json::from_str::<JournalLine>(&line)
            && let Some(found) = entry.meta
        {
            meta = Some(found);
        }
    }
    let Some(meta) = meta else {
        return header;
    };
    if let Some(dir) = meta.working_dir.filter(|dir| !dir.trim().is_empty()) {
        header.working_dir = dir;
    }
    header.title = meta
        .custom_title
        .or(meta.title)
        .filter(|text| !text.trim().is_empty())
        .or(header.title);
    header.updated_at = meta
        .last_active_at
        .or(meta.updated_at)
        .or(header.updated_at);
    header.client_instance_id = meta.client_instance_id.or(header.client_instance_id);
    header
}

/// Opaque pagination token; carries only an offset so it stays valid while
/// the store changes underneath.
#[derive(Serialize, Deserialize)]
struct ListCursor {
    offset: usize,
}

fn encode_cursor(offset: usize) -> String {
    let bytes = serde_json::to_vec(&ListCursor { offset }).unwrap_or_default();
    hex::encode(bytes)
}

fn decode_cursor(cursor: &str) -> Result<usize> {
    let bytes = hex::decode(cursor).map_err(|_| anyhow::anyhow!("invalid session/list cursor"))?;
    let cursor: ListCursor = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid session/list cursor"))?;
    Ok(cursor.offset)
}

fn session_info_json(session: &ListedSession) -> Value {
    let mut info = serde_json::Map::new();
    info.insert(
        "sessionId".to_string(),
        Value::String(session.session_id.clone()),
    );
    info.insert(
        "cwd".to_string(),
        Value::String(session.working_dir.clone()),
    );
    if let Some(title) = &session.title {
        info.insert("title".to_string(), Value::String(title.clone()));
    }
    info.insert(
        "updatedAt".to_string(),
        Value::String(session.updated_at.to_rfc3339()),
    );
    Value::Object(info)
}

#[cfg(test)]
#[path = "session_list_tests.rs"]
mod session_list_tests;
