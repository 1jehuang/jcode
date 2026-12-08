use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::recent_session_index::{self, RecentSessionMetadata};

pub(super) const PAGE_SIZE: usize = 50;

pub(super) struct ListedSession {
    pub session_id: String,
    pub working_dir: String,
    pub title: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// One `session/list` response body built from the request params.
///
/// Returns `Err` for a non-absolute `cwd` or a malformed `cursor`; the
/// handler maps both onto the JSON-RPC invalid-params error.
pub(super) fn session_list_result(params: &Value) -> Result<Value> {
    let cwd = params.get("cwd").and_then(Value::as_str);
    if let Some(cwd) = cwd
        && !std::path::Path::new(cwd).is_absolute()
    {
        anyhow::bail!("session/list requires an absolute cwd");
    }
    let cursor = params.get("cursor").and_then(Value::as_str);
    let (sessions, next_cursor) = session_list_page(cwd, cursor)?;
    let mut result = json!({ "sessions": sessions });
    if let Some(next_cursor) = next_cursor {
        result["nextCursor"] = json!(next_cursor);
    }
    Ok(result)
}

/// One `session/list` page: newest-first sessions plus the cursor for the
/// next page when more remain.
fn session_list_page(
    cwd_filter: Option<&str>,
    cursor: Option<&str>,
) -> Result<(Vec<Value>, Option<String>)> {
    let offset = match cursor {
        Some(cursor) => decode_cursor(cursor)?,
        None => 0,
    };
    let sessions = list_sessions(cwd_filter)?;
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
fn list_sessions(cwd_filter: Option<&str>) -> Result<Vec<ListedSession>> {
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
        // The index is recency-ordered, not grouped by working dir, so
        // non-matches are skipped without ending the scan.
        if cwd_filter.is_some_and(|filter| filter != working_dir) {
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
        // internal marker.
        if crate::storage::session_is_internal(session_id) || entry.is_debug {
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
        indexed.insert(session_id.clone());
    }

    for session in scan_session_store(cwd_filter, &indexed)? {
        if !indexed.contains(&session.session_id) {
            sessions.push(session);
        }
    }

    sessions.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then(a.session_id.cmp(&b.session_id))
    });
    Ok(sessions)
}

/// Persisted sessions not covered by the recent-session index, read from
/// `sessions/session_*.json` without parsing message payloads: the fields we
/// need live in the snapshot header, and records can be hundreds of MB.
fn scan_session_store(
    cwd_filter: Option<&str>,
    indexed_ids: &std::collections::HashSet<String>,
) -> Result<Vec<ListedSession>> {
    let dir = crate::storage::jcode_dir()?.join("sessions");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(Vec::new());
    };
    let mut sessions = Vec::new();
    for entry in entries.flatten() {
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
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Some(header) = read_session_header(&path) else {
            continue;
        };
        if cwd_filter.is_some_and(|filter| filter != header.working_dir) {
            continue;
        }
        if header.internal {
            continue;
        }
        // A `parent_id` alone does not mean internal: user-facing forks
        // (`session/fork`) copy a saved parent, while spawned workers are
        // flagged by the runtime `internal_pids` marker, which is the
        // authoritative signal and was already checked above.
        let updated_at = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|duration| DateTime::from_timestamp_millis(duration.as_millis() as i64))
            .unwrap_or(DateTime::UNIX_EPOCH);
        sessions.push(ListedSession {
            session_id: stem.to_string(),
            working_dir: header.working_dir,
            title: header.title,
            updated_at,
        });
    }
    Ok(sessions)
}

struct SessionHeader {
    working_dir: String,
    title: Option<String>,
    /// Debug/test sessions, which `session/list` must not report as
    /// top-level loadable sessions. A `parent_id` alone is not enough:
    /// user-created forks also carry one.
    internal: bool,
}

/// Top-level string fields of a session snapshot, read by skipping nested
/// values so megabyte `messages` arrays do not hide header fields or leak a
/// matching key from inside a saved tool call (e.g. `session_search`).
fn read_session_header(path: &std::path::Path) -> Option<SessionHeader> {
    let file = std::fs::File::open(path).ok()?;
    let mut de = serde_json::Deserializer::from_reader(std::io::BufReader::new(file));
    let map = serde_json::Map::deserialize(&mut de).ok()?;
    let working_dir = map
        .get("working_dir")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())?
        .to_string();
    let title = map
        .get("custom_title")
        .or_else(|| map.get("title"))
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string);
    let internal = map
        .get("is_debug")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(SessionHeader {
        working_dir,
        title,
        internal,
    })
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
