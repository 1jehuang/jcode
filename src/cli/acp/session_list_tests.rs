//! Coverage for `session/list` result construction: the snapshot scan for
//! unindexed sessions, journal-header metadata applied on top of snapshot
//! headers, and the indexed-skip plus cwd-filter rules shared by both paths.

use super::*;
use crate::recent_session_index::{self, RecentSessionMetadata};
use std::path::PathBuf;

/// Scoped `JCODE_HOME` pointing at a temp dir, so `session/list` reads this
/// test's session store instead of the real install. Each test also takes the
/// process-wide test-env lock itself (`storage::lock_test_env`), because the
/// SQLite index connection cache is keyed by path and other tests swap
/// `JCODE_HOME` concurrently.
struct SessionListHome {
    _directory: tempfile::TempDir,
    previous_home: Option<std::ffi::OsString>,
    previous_runtime_dir: Option<std::ffi::OsString>,
}

impl SessionListHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("session/list test home");
        let previous_home = jcode_env::var_os("JCODE_HOME");
        let previous_runtime_dir = jcode_env::var_os("JCODE_RUNTIME_DIR");
        crate::env::set_var("JCODE_HOME", directory.path());
        crate::env::set_var("JCODE_RUNTIME_DIR", directory.path().join("runtime"));
        Self {
            _directory: directory,
            previous_home,
            previous_runtime_dir,
        }
    }

    fn sessions_dir(&self) -> PathBuf {
        self._directory.path().join("sessions")
    }
}

impl Drop for SessionListHome {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous_home {
            crate::env::set_var("JCODE_HOME", previous);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
        if let Some(previous) = &self.previous_runtime_dir {
            crate::env::set_var("JCODE_RUNTIME_DIR", previous);
        } else {
            crate::env::remove_var("JCODE_RUNTIME_DIR");
        }
    }
}

fn write_snapshot(home: &SessionListHome, session_id: &str, working_dir: &str) {
    std::fs::create_dir_all(home.sessions_dir()).expect("create sessions dir");
    let snapshot = json!({
        "session_id": session_id,
        "working_dir": working_dir,
        "messages": [],
    });
    std::fs::write(
        home.sessions_dir().join(format!("{session_id}.json")),
        serde_json::to_vec(&snapshot).expect("serialize snapshot"),
    )
    .expect("write snapshot");
}

fn index_entry(session_id: &str, working_dir: &str, updated_at_ms: i64) -> RecentSessionMetadata {
    RecentSessionMetadata {
        session_id: session_id.to_string(),
        working_dir: Some(working_dir.to_string()),
        generated_title: None,
        custom_title: None,
        todo_title: None,
        saved: false,
        save_label: None,
        updated_at_ms,
        last_active_at_ms: None,
        is_debug: false,
        is_debug_verified: true,
    }
}

fn listed_ids(result: &Value) -> Vec<&str> {
    result["sessions"]
        .as_array()
        .expect("sessions array")
        .iter()
        .map(|session| session["sessionId"].as_str().expect("sessionId string"))
        .collect()
}

/// `apply_journal_header` (session_list.rs:277, reached from the snapshot scan
/// at :170): an unindexed session whose journal carries newer metadata must
/// report the journal's working dir, title, and timestamp, not the stale
/// snapshot header or file mtime.
#[test]
fn unindexed_snapshot_uses_journal_metadata_over_stale_snapshot() {
    let _guard = crate::storage::lock_test_env();
    let _home = SessionListHome::new();
    write_snapshot(&_home, "session_journal", "/old/project");
    let journal = json!({
        "meta": {
            "title": "Journal title",
            "working_dir": "/new/project",
            "updated_at": "2026-01-01T00:00:00Z",
        }
    });
    std::fs::write(
        _home.sessions_dir().join("session_journal.journal.jsonl"),
        format!("{journal}\n"),
    )
    .expect("write journal");

    let result = session_list_result(&json!({})).expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions array");
    assert_eq!(sessions.len(), 1, "{result:?}");
    let session = &sessions[0];
    assert_eq!(session["sessionId"], "session_journal");
    assert_eq!(session["cwd"], "/new/project");
    assert_eq!(session["title"], "Journal title");
    assert_eq!(session["updatedAt"], "2026-01-01T00:00:00+00:00");
    assert!(
        result.get("nextCursor").is_none(),
        "one session fits a single page: {result:?}"
    );
}

/// A snapshot without a journal falls back to the snapshot header itself, so
/// the scan resolves pre-index installs that never wrote a journal.
#[test]
fn unindexed_snapshot_without_journal_uses_snapshot_header() {
    let _guard = crate::storage::lock_test_env();
    let _home = SessionListHome::new();
    write_snapshot(&_home, "session_plain", "/plain/project");

    let result = session_list_result(&json!({})).expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions array");
    assert_eq!(sessions.len(), 1, "{result:?}");
    assert_eq!(sessions[0]["sessionId"], "session_plain");
    assert_eq!(sessions[0]["cwd"], "/plain/project");
    assert!(
        sessions[0].get("title").is_none(),
        "no title to report: {result:?}"
    );
}

/// Indexed sessions are skipped in the snapshot scan (session_list.rs:86,
/// :155): an index entry whose working dir fails the cwd filter still marks
/// the id as indexed, so the scan must not resurrect it from its snapshot -
/// whose own header matches the filter and would otherwise pass it.
#[test]
fn indexed_session_is_skipped_by_snapshot_scan_even_when_filtered_from_index() {
    let _guard = crate::storage::lock_test_env();
    let _home = SessionListHome::new();
    // Both snapshots carry the filtered working dir; only the first is in
    // the index under a different dir, so only the indexed-skip guard can
    // tell them apart.
    write_snapshot(&_home, "session_indexed", "/wanted/project");
    write_snapshot(&_home, "session_scanonly", "/wanted/project");
    recent_session_index::upsert(&index_entry(
        "session_indexed",
        "/indexed/project",
        1_700_000_000_000,
    ))
    .expect("upsert index entry");

    let result =
        session_list_result(&json!({"cwd": "/wanted/project"})).expect("session/list result");
    assert_eq!(
        listed_ids(&result),
        vec!["session_scanonly"],
        "the indexed session must not come back through the snapshot scan: {result:?}"
    );
    assert_eq!(result["sessions"][0]["cwd"], "/wanted/project");
}

/// The cwd filter also governs the unindexed snapshot path (session_list.rs:171
/// via :170 in `apply_journal_header`'s caller): a snapshot whose journal moved
/// the working dir elsewhere is filtered by the journal's dir, not the stale
/// snapshot header.
#[test]
fn cwd_filter_applies_after_journal_header() {
    let _guard = crate::storage::lock_test_env();
    let _home = SessionListHome::new();
    write_snapshot(&_home, "session_moved", "/old/project");
    write_snapshot(&_home, "session_stays", "/wanted/project");
    let journal = json!({
        "meta": {
            "working_dir": "/elsewhere/project",
            "updated_at": "2026-02-02T00:00:00Z",
        }
    });
    std::fs::write(
        _home.sessions_dir().join("session_moved.journal.jsonl"),
        format!("{journal}\n"),
    )
    .expect("write journal");

    let result =
        session_list_result(&json!({"cwd": "/wanted/project"})).expect("session/list result");
    assert_eq!(
        listed_ids(&result),
        vec!["session_stays"],
        "the journal moved session_moved out of /wanted/project: {result:?}"
    );
}

/// A legacy store with more unindexed snapshots than SCAN_LIMIT must not
/// hide later entries: each page resolves SCAN_LIMIT new ones, and cached
/// metadata keeps earlier pages' work, so paging through reaches every
/// session instead of revisiting the same first subset.
#[test]
fn later_pages_reach_sessions_past_scan_limit() {
    let _guard = crate::storage::lock_test_env();
    let _home = SessionListHome::new();
    let total = SCAN_LIMIT + 20;
    for i in 0..total {
        write_snapshot(&_home, &format!("session_{i:04}"), "/project");
    }

    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..20 {
        let result = session_list_result(&json!({
            "cwd": "/project",
            "cursor": cursor.as_deref(),
        }))
        .expect("session/list result");
        seen.extend(listed_ids(&result).into_iter().map(str::to_string));
        cursor = result
            .get("nextCursor")
            .and_then(|value| value.as_str())
            .map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(
        seen.len(),
        total,
        "paging must list every snapshot, missing: {:?}",
        (0..total)
            .map(|i| format!("session_{i:04}"))
            .filter(|id: &String| !seen.iter().any(|seen| seen == id))
            .collect::<Vec<_>>()
            .len()
    );
    assert!(
        cursor.is_none(),
        "the cursor must end after the last session"
    );
}
