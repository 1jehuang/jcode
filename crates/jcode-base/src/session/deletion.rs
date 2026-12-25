//! Local, closed sessions only. Never interpret a remote address as a path.
use super::{Session, SessionStatus};
use jcode_todo_policy::store::{TodoFile, cancellation_path, todo_file_path};
use rusqlite::{Connection, OpenFlags};
use std::{fs, io, path::Path};

pub fn local_id(id: &str) -> bool {
    id.starts_with("session_")
        && id.len() > 8
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn regular(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => Err(io::Error::other("Expected a regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

// Bound the number of lock files. Concurrent saves share a stripe, deletion
// requires exclusive access and fails immediately if a save is in flight.
pub(super) fn session_lock(dir: &Path, id: &str, exclusive: bool) -> io::Result<fs::File> {
    fs::create_dir_all(dir)?;
    let stripe = id
        .bytes()
        .fold(0u8, |a, b| a.wrapping_mul(31).wrapping_add(b));
    let path = dir.join(format!(".session-{stripe:02x}.lock"));
    regular(&path)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    if exclusive {
        file.try_lock().map_err(io::Error::from)?;
    } else {
        file.lock_shared()?;
    }
    Ok(file)
}

/// Hold from before reading a transcript until its ownership or index row is published.
pub fn guard_session_read(id: &str) -> anyhow::Result<fs::File> {
    let dir = crate::storage::jcode_dir()?.join("sessions");
    Ok(session_lock(&dir, id, false)?)
}

fn stamp(path: &Path) -> io::Result<Option<(u64, std::time::SystemTime)>> {
    if !regular(path)? {
        return Ok(None);
    }
    let meta = path.symlink_metadata()?;
    Ok(Some((meta.len(), meta.modified()?)))
}

/// Call on a worker: even skipping message fields requires walking the JSON.
pub fn delete_closed(home: &Path, id: &str) -> Result<(), Box<dyn std::error::Error>> {
    if !local_id(id) || !home.is_absolute() {
        return Err("Invalid local session".into());
    }
    let dir = home.join("sessions");
    if !dir.symlink_metadata()?.is_dir() {
        return Err("Expected a local sessions directory".into());
    }
    let _guard = session_lock(&dir, id, true)?;
    let snapshot = dir.join(format!("{id}.json"));
    if !regular(&snapshot)? {
        return Err("No local transcript".into());
    }
    let journal = dir.join(format!("{id}.journal.jsonl"));
    let stamps = || -> io::Result<_> { Ok((stamp(&snapshot)?, stamp(&journal)?)) };
    let before = stamps()?;
    let record = Session::load_snapshot(&snapshot, true)?;
    if record.id != id || record.status != SessionStatus::Closed {
        return Err("Only closed sessions can be deleted".into());
    }

    let mut files = vec![
        snapshot.with_extension("bak"),
        dir.join(format!("{id}.agent-models.meta")),
        dir.join(format!("{id}.agent-models.bak")),
        dir.join(format!("{id}.journal.corrupt.jsonl")),
    ];
    let todos = home.join("todos");
    if todos.try_exists()? {
        if !todos.symlink_metadata()?.is_dir() {
            return Err("Expected a local todos directory".into());
        }
        let cancellations = cancellation_path(home, id)?;
        let parent = cancellations.parent().unwrap();
        if parent.try_exists()? && !parent.symlink_metadata()?.is_dir() {
            return Err("Expected a local cancellation directory".into());
        }
        for path in [
            TodoFile::Todos,
            TodoFile::Plan,
            TodoFile::Goals,
            TodoFile::ReviewState,
            TodoFile::GateObservations,
            TodoFile::LaneLinks,
        ]
        .into_iter()
        .map(|kind| todo_file_path(home, id, kind))
        .chain([cancellations])
        {
            files.push(path.with_extension("bak"));
            files.push(path);
        }
    }
    // The shrink guard also preserves timestamped snapshots and journals.
    let prefixes = [
        format!("{id}.json.pre-wipe-"),
        format!("{id}.journal.jsonl.pre-wipe-"),
    ];
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| {
            prefixes.iter().any(|prefix| {
                name.strip_prefix(prefix.as_str())
                    .and_then(|s| s.strip_suffix(".bak"))
                    .is_some_and(|n| n.parse::<u64>().is_ok())
            })
        }) {
            files.push(entry.path());
        }
    }
    // Invalidate only the derived Jcode search cache, never external indexes.
    let cache = home.join("cache");
    if cache.try_exists()? {
        if !cache.symlink_metadata()?.is_dir() {
            return Err("Expected a local cache directory".into());
        }
        files.push(cache.join("session_search_jcode_index_v2.bin"));
    }
    files.push(journal.clone());
    let mut remove = Vec::new();
    for path in files {
        if regular(&path)? {
            remove.push(path);
        }
    }
    let db = home.join("session-metadata-v1.sqlite3");
    let mut connection = if regular(&db)? {
        Some(Connection::open_with_flags(
            db,
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?)
    } else {
        None
    };
    let tx = connection
        .as_mut()
        .map(Connection::transaction)
        .transpose()?;
    if let Some(tx) = &tx {
        tx.execute("DELETE FROM recent_sessions WHERE session_id = ?1", [id])?;
    }
    // Recheck ownership after the potentially slow reads and database lock.
    let validate = || -> Result<(), Box<dyn std::error::Error>> {
        if home.join("active_pids").join(id).try_exists()?
            || home.join("streaming_pids").join(id).try_exists()?
            || home
                .join("session_leases")
                .join(format!("{id}.json"))
                .try_exists()?
            || stamps()? != before
        {
            return Err("Session is in use or has changed".into());
        }
        Ok(())
    };
    validate()?;
    if let Some(tx) = tx {
        tx.commit()?;
    }
    validate()?;
    for path in remove {
        fs::remove_file(path)?;
    }
    fs::remove_file(snapshot)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sessions");
        fs::create_dir(&dir).unwrap();
        let mut session = Session::create_with_id("session_a".into(), None, None);
        session.status = SessionStatus::Closed;
        fs::write(
            dir.join("session_a.json"),
            serde_json::to_vec(&session).unwrap(),
        )
        .unwrap();
        tmp
    }

    #[test]
    fn deletes_only_selected_history_and_invalidates_local_cache() {
        let tmp = fixture();
        let home = tmp.path();
        let dir = home.join("sessions");
        for suffix in [
            "bak",
            "agent-models.meta",
            "agent-models.bak",
            "journal.corrupt.jsonl",
            "json.pre-wipe-123.bak",
        ] {
            fs::write(dir.join(format!("session_a.{suffix}")), "backup").unwrap();
        }
        let todos = home.join("todos");
        fs::create_dir(&todos).unwrap();
        for kind in [
            TodoFile::ReviewState,
            TodoFile::GateObservations,
            TodoFile::LaneLinks,
        ] {
            let path = todo_file_path(home, "session_a", kind);
            fs::write(&path, "private").unwrap();
            fs::write(path.with_extension("bak"), "backup").unwrap();
        }
        let neighbor = dir.join("session_ab.json");
        fs::write(&neighbor, "unrelated").unwrap();
        let cache = home.join("cache");
        fs::create_dir(&cache).unwrap();
        for source in ["jcode", "codex"] {
            fs::write(
                cache.join(format!("session_search_{source}_index_v2.bin")),
                "index",
            )
            .unwrap();
        }
        let db = Connection::open(home.join("session-metadata-v1.sqlite3")).unwrap();
        db.execute_batch("CREATE TABLE recent_sessions(session_id TEXT); INSERT INTO recent_sessions VALUES ('session_a'), ('session_ab');").unwrap();
        delete_closed(home, "session_a").unwrap();
        assert_eq!(fs::read_dir(todos).unwrap().count(), 0);
        assert_eq!(
            fs::read_dir(dir)
                .unwrap()
                .filter(|e| !e
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".lock"))
                .count(),
            1
        );
        assert!(neighbor.exists());
        assert!(!cache.join("session_search_jcode_index_v2.bin").exists());
        assert!(cache.join("session_search_codex_index_v2.bin").exists());
        let remaining: String = db
            .query_row(
                "SELECT group_concat(session_id) FROM recent_sessions",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, "session_ab");
    }

    #[test]
    fn refuses_to_delete_if_metadata_cannot_be_updated() {
        let tmp = fixture();
        let home = tmp.path();
        fs::write(home.join("session-metadata-v1.sqlite3"), "invalid").unwrap();
        assert!(delete_closed(home, "session_a").is_err());
        assert!(home.join("sessions/session_a.json").exists());
    }

    #[test]
    fn refuses_concurrent_save_and_replayed_active_status() {
        let tmp = fixture();
        let dir = tmp.path().join("sessions");
        let guard = session_lock(&dir, "session_a", false).unwrap();
        assert!(delete_closed(tmp.path(), "session_a").is_err());
        drop(guard);
        let mut active = Session::create_with_id("session_a".into(), None, None);
        active.status = SessionStatus::Active;
        let entry = serde_json::json!({"meta":active.journal_meta()});
        fs::write(dir.join("session_a.journal.jsonl"), format!("{entry}\n")).unwrap();
        assert!(delete_closed(tmp.path(), "session_a").is_err());
        assert!(dir.join("session_a.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_redirected_cancellation_history() {
        let tmp = fixture();
        let home = tmp.path();
        fs::create_dir(home.join("todos")).unwrap();
        let outside = home.join("other");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("session_a.json"), "unrelated").unwrap();
        std::os::unix::fs::symlink(&outside, home.join("todos/cancellations")).unwrap();
        assert!(delete_closed(home, "session_a").is_err());
        assert!(outside.join("session_a.json").exists());
        assert!(home.join("sessions/session_a.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_backup_prevents_removal_of_any_files() {
        let tmp = fixture();
        let dir = tmp.path().join("sessions");
        let unrelated = tmp.path().join("unrelated");
        fs::write(&unrelated, "keep").unwrap();
        std::os::unix::fs::symlink(&unrelated, dir.join("session_a.bak")).unwrap();
        assert!(delete_closed(tmp.path(), "session_a").is_err());
        assert!(dir.join("session_a.json").exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn rejects_remote_paths_active_sessions_and_mismatched_records() {
        let tmp = fixture();
        let home = tmp.path();
        for id in [
            "ssh://host/session_a",
            "session_../foo",
            "session_a\\other",
            "session_a.json",
        ] {
            assert!(!local_id(id));
        }
        let active = home.join("active_pids");
        fs::create_dir(&active).unwrap();
        fs::write(active.join("session_a"), "123").unwrap();
        assert!(delete_closed(home, "session_a").is_err());
        fs::remove_file(active.join("session_a")).unwrap();
        let path = home.join("sessions/session_a.json");
        for record in [
            r#"{"id":"session_a","status":"Active"}"#,
            r#"{"id":"session_b","status":"Closed"}"#,
        ] {
            fs::write(&path, record).unwrap();
            assert!(delete_closed(home, "session_a").is_err());
            assert!(path.exists());
        }
    }
}
