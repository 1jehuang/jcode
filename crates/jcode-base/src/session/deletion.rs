//! Local, closed sessions only. Never interpret a remote address as a path.
use super::{Session, SessionStatus};
use jcode_todo_policy::store::{TodoFile, cancellation_path, todo_file_path};
use rusqlite::{Connection, OpenFlags};
use std::{fs, io, path::Path};

pub fn local_id(id: &str) -> bool {
    [
        "session_",
        "imported_cc_",
        "imported_codex_",
        "imported_opencode_",
        "imported_pi_",
        "imported_cursor_",
    ]
    .iter()
    .any(|prefix| {
        id.strip_prefix(*prefix)
            .is_some_and(|suffix| !suffix.is_empty())
    }) && id.len() <= 128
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
    let stripe = id
        .bytes()
        .fold(0u8, |a, b| a.wrapping_mul(31).wrapping_add(b));
    lock_file(
        dir.parent()
            .ok_or_else(|| io::Error::other("Missing home"))?,
        &format!("{stripe:02x}.lock"),
        exclusive,
    )
}

/// Coordinate catalog publication with deletion across processes.
pub fn guard_catalog(home: &Path) -> io::Result<fs::File> {
    lock_file(home, "catalog.lock", false)
}

fn lock_file(home: &Path, name: &str, exclusive: bool) -> io::Result<fs::File> {
    let locks = home.join("session-locks");
    crate::storage::ensure_dir(&locks).map_err(io::Error::other)?;
    if !locks.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("Invalid lock directory"));
    }
    let path = locks.join(name);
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
pub fn delete_closed(
    home: &Path,
    id: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    delete_with_unlink(home, id, |path| fs::remove_file(path))
}

fn delete_with_unlink(
    home: &Path,
    id: &str,
    unlink: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if !local_id(id) || !home.is_absolute() {
        return Err("Invalid local session".into());
    }
    let dir = home.join("sessions");
    if !dir.symlink_metadata()?.is_dir() {
        return Err("Expected a local sessions directory".into());
    }
    let _guard = session_lock(&dir, id, true)?;
    let snapshot = dir.join(format!("{id}.json"));
    let marker = home.join("session-locks").join(format!("{id}.deleted"));
    let retry = regular(&marker)? && !regular(&snapshot)?;
    let journal = dir.join(format!("{id}.journal.jsonl"));
    let stamps = || -> io::Result<_> { Ok((stamp(&snapshot)?, stamp(&journal)?)) };
    let before = stamps()?;
    let epoch = if retry {
        fs::read_to_string(&marker)?.parse::<u64>()?
    } else {
        if before.0.is_none() {
            return Err("No local transcript".into());
        }
        let record = Session::load_snapshot(&snapshot, true)?;
        if record.id != id || record.status != SessionStatus::Closed {
            return Err("Only closed sessions can be deleted".into());
        }
        record.migration_epoch
    };
    let _writers = crate::storage::sidecar_lock(home, true)?;
    let mut files = vec![
        snapshot.with_extension("bak"),
        dir.join(format!("{id}.agent-models.meta")),
        dir.join(format!("{id}.agent-models.bak")),
        dir.join(format!("{id}.journal.corrupt.jsonl")),
    ];
    let pending = home.join("pending-soft-interrupts");
    if pending.try_exists()? {
        if !pending.symlink_metadata()?.is_dir() {
            return Err("Invalid pending interrupt directory".into());
        }
        files.push(pending.join(format!("{id}.json")));
        files.push(pending.join(format!("{id}.bak")));
    }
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
        // A primary todo file and another session's suffixed sidecar can alias.
        for kind in [
            TodoFile::Plan,
            TodoFile::Goals,
            TodoFile::ReviewState,
            TodoFile::GateObservations,
            TodoFile::LaneLinks,
        ] {
            let example = todo_file_path(home, "x", kind);
            let suffix = &example.file_stem().unwrap().to_str().unwrap()[1..];
            for other in [
                Some(format!("{id}{suffix}")),
                id.strip_suffix(suffix).map(str::to_owned),
            ]
            .into_iter()
            .flatten()
            {
                if dir.join(format!("{other}.json")).try_exists()? {
                    return Err("Ambiguous todo ownership with another session".into());
                }
            }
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
    let _catalog = lock_file(home, "catalog.lock", true)?;
    let cache = home.join("cache");
    if cache.try_exists()? {
        if !cache.symlink_metadata()?.is_dir() {
            return Err("Expected a local cache directory".into());
        }
        files.push(cache.join("session_search_jcode_index_v2.bin"));
    }
    files.push(journal.clone());
    // Match only storage's exact <stem>.tmp.<pid>.<nonce> format.
    let mut stems = std::collections::HashMap::<_, std::collections::HashSet<_>>::new();
    for path in files.iter().chain([&snapshot]) {
        if path.parent() != Some(cache.as_path()) {
            stems
                .entry(path.parent().unwrap().to_owned())
                .or_default()
                .insert(path.file_stem().unwrap().to_owned());
        }
    }
    for (parent, names) in stems {
        if !parent.try_exists()? {
            continue;
        }
        for entry in fs::read_dir(parent)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some((stem, tail)) = name.to_str().and_then(|s| s.rsplit_once(".tmp.")) else {
                continue;
            };
            if names.contains(std::ffi::OsStr::new(stem))
                && tail
                    .split_once('.')
                    .is_some_and(|(pid, n)| pid.parse::<u32>().is_ok() && n.parse::<u64>().is_ok())
            {
                files.push(entry.path());
            }
        }
    }
    let mut remove = Vec::new();
    for path in files {
        if regular(&path)? {
            remove.push(path);
        }
    }
    let db = home.join("session-metadata-v1.sqlite3");
    let mut connection = if regular(&db)? {
        Some(Connection::open_with_flags(
            &db,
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
    let validate = || -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let leases = home.join("session_leases");
        if leases.try_exists()? {
            if !leases.symlink_metadata()?.is_dir() {
                return Err("Invalid lease directory".into());
            }
            let path = leases.join(format!("{id}.json"));
            if regular(&path)? {
                let lease: crate::storage::SessionLease = serde_json::from_slice(&fs::read(path)?)?;
                if lease.session_id != id || !lease.is_here() || lease.epoch != epoch {
                    return Err("Session has migrated or changed ownership".into());
                }
            }
        }
        if home.join("active_pids").join(id).try_exists()?
            || home.join("streaming_pids").join(id).try_exists()?
            || stamps()? != before
        {
            return Err("Session is in use or has changed".into());
        }
        Ok(())
    };
    validate()?;
    // Keep the DELETE uncommitted through marker creation and unlink.
    // Returning early drops the transaction and restores the entire index row.
    if !retry {
        use std::io::Write;
        let mut file = fs::File::create(&marker)?;
        write!(file, "{epoch}")?;
        file.sync_all()?;
        drop(file);
        if let Err(error) = unlink(&snapshot) {
            fs::remove_file(&marker)?;
            return Err(error.into());
        }
    }
    if let Some(tx) = tx {
        // If commit fails after unlink, the synced marker allows a retry by ID.
        tx.commit()?;
    } else if regular(&db)? {
        // A first bootstrap may have created the database during deletion.
        let db = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.execute("DELETE FROM recent_sessions WHERE session_id = ?1", [id])?;
    }
    for path in remove {
        match fs::remove_file(path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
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
        let pending = home.join("pending-soft-interrupts");
        fs::create_dir(&pending).unwrap();
        for suffix in ["json", "bak"] {
            fs::write(pending.join(format!("session_a.{suffix}")), "private").unwrap();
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
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        assert!(neighbor.exists());
        assert_eq!(fs::read_dir(pending).unwrap().count(), 0);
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
    fn catalog_and_lease_fence_deletion_until_returned() {
        assert!(local_id("imported_cc_a") && local_id("imported_codex_b"));
        assert!(!local_id("imported_cc_../a"));
        let tmp = fixture();
        let home = tmp.path();
        let writer = crate::storage::guard_sidecar_write(home, "session_a").unwrap();
        assert!(delete_closed(home, "session_a").is_err());
        drop(writer);
        let guard = guard_catalog(home).unwrap();
        assert!(delete_closed(home, "session_a").is_err());
        drop(guard);
        let dir = home.join("session_leases");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("session_a.json");
        for (epoch, away) in [(0, Some("remote")), (1, None), (0, None)] {
            let lease = serde_json::json!({"session_id":"session_a","epoch":epoch,"away_host":away,"updated_at":"now"});
            fs::write(&path, lease.to_string()).unwrap();
            assert_eq!(
                delete_closed(home, "session_a").is_ok(),
                epoch == 0 && away.is_none()
            );
        }
        assert!(path.exists());
    }

    #[test]
    fn retries_cleanup_after_snapshot_removal() {
        let tmp = fixture();
        let home = tmp.path();
        let dir = home.join("sessions");
        fs::create_dir(home.join("session-locks")).unwrap();
        fs::write(home.join("session-locks/session_a.deleted"), "0").unwrap();
        fs::remove_file(dir.join("session_a.json")).unwrap();
        fs::write(dir.join("session_a.journal.jsonl"), "private").unwrap();
        fs::write(dir.join("session_a.tmp.123.456"), "private").unwrap();
        fs::write(dir.join("session_a.tmp.123.other"), "keep").unwrap();
        delete_closed(home, "session_a").unwrap();
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        assert!(crate::storage::guard_sidecar_write(home, "session_a").is_err());
    }

    #[test]
    fn rejects_ambiguous_todo_ownership_in_both_directions() {
        let tmp = fixture();
        let home = tmp.path();
        fs::create_dir(home.join("todos")).unwrap();
        let other = Session::create_with_id("session_a-plan".into(), None, None);
        let mut other = other;
        other.status = SessionStatus::Closed;
        fs::write(
            home.join("sessions/session_a-plan.json"),
            serde_json::to_vec(&other).unwrap(),
        )
        .unwrap();
        for id in ["session_a", "session_a-plan"] {
            assert!(delete_closed(home, id).is_err());
        }
    }

    #[test]
    fn failed_unlink_preserves_index_row_and_allows_retry() {
        let tmp = fixture();
        let home = tmp.path();
        let db = Connection::open(home.join("session-metadata-v1.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TABLE recent_sessions(session_id TEXT, title TEXT);
            INSERT INTO recent_sessions VALUES ('session_a', 'Original');",
        )
        .unwrap();
        let error = delete_with_unlink(home, "session_a", |_| {
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(home.join("sessions/session_a.json").is_file());
        assert!(!home.join("session-locks/session_a.deleted").exists());
        let title: String = db
            .query_row(
                "SELECT title FROM recent_sessions WHERE session_id='session_a'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(title, "Original");
        delete_closed(home, "session_a").unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM recent_sessions", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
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
