use super::*;

struct HomeGuard(Option<std::ffi::OsString>);

impl HomeGuard {
    fn set(path: &std::path::Path) -> Self {
        let previous = jcode_env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", path);
        Self(previous)
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        match self.0.take() {
            Some(previous) => crate::env::set_var("JCODE_HOME", previous),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }
}

fn session(id: &str, title: &str) -> Session {
    let mut session = Session::create_with_id(id.to_owned(), None, Some(title.to_owned()));
    session.short_name = Some(format!("short-{id}"));
    session
}

#[test]
fn migrates_old_schema_without_treating_metadata_as_resume_entries() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let path = home.path().join("session-metadata-v1.sqlite3");
    {
        let connection = Connection::open(&path)?;
        connection.execute_batch(
            "CREATE TABLE recent_sessions (
                session_id TEXT PRIMARY KEY NOT NULL,
                working_dir TEXT,
                generated_title TEXT,
                custom_title TEXT,
                todo_title TEXT,
                updated_at_ms INTEGER NOT NULL,
                last_active_at_ms INTEGER
             );
             INSERT INTO recent_sessions (session_id, generated_title, updated_at_ms)
             VALUES ('legacy', 'Legacy metadata', 123);",
        )?;
    }
    let connection = open_at(&path)?;
    // Every new column must exist even for the oldest supported schema.
    let migrated: (Option<String>, Option<String>, Option<String>) = connection.query_row(
        "SELECT resume_short_name, resume_fingerprint, resume_updated_at
         FROM recent_sessions WHERE session_id = 'legacy'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(migrated, (None, None, None));
    assert_eq!(
        recent_with(&connection, 10)?[0].generated_title.as_deref(),
        Some("Legacy metadata")
    );
    assert!(resume_entries()?.is_empty());
    // Reopening an already migrated database must be safe too.
    drop(open_at(&path)?);
    Ok(())
}

#[test]
fn first_upgrade_backfills_debug_flags_on_the_same_open() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut debug_session = session("session_sqlite_debug_first_upgrade", "Debug session");
    debug_session.is_debug = true;
    debug_session.save()?;
    let index_path = crate::storage::jcode_dir()?.join("session-metadata-v1.sqlite3");
    {
        // Simulate a pre-upgrade database: the index table exists with rows
        // but no is_debug column and no marker table, as created by an older
        // binary. save()'s connection already migrated the shared schema, so
        // rewrite the table back to the old shape like the retry test does.
        let connection = Connection::open(&index_path)?;
        connection.execute_batch(
            "CREATE TABLE recent_sessions_old AS SELECT * FROM recent_sessions;
             DROP TABLE recent_sessions;
             CREATE TABLE recent_sessions (
                 session_id TEXT PRIMARY KEY NOT NULL,
                 working_dir TEXT,
                 generated_title TEXT,
                 custom_title TEXT,
                 todo_title TEXT,
                 updated_at_ms INTEGER NOT NULL,
                 last_active_at_ms INTEGER
             );
             INSERT INTO recent_sessions (session_id, generated_title, updated_at_ms)
             SELECT session_id, generated_title, updated_at_ms FROM recent_sessions_old;
             DROP TABLE recent_sessions_old;",
        )?;
    }
    // The FIRST open after the upgrade must backfill: it adds the column
    // (ALTER defaults every row to 0), inserts the pending marker, and then
    // reads the marker back inside the same open, collecting the ids and
    // writing the real flags before this call returns.
    let connection = open_at(&index_path)?;
    let entries = recent_with(&connection, 10)?;
    let debug_entry = entries
        .iter()
        .find(|entry| entry.session_id == debug_session.id)
        .unwrap();
    assert!(
        debug_entry.is_debug,
        "first upgrade open must backfill the debug flag"
    );
    // The marker must clear once the backfill commits, so later opens skip it.
    let pending: i64 = connection.query_row(
        "SELECT pending FROM session_index_migration_state WHERE key = 'is_debug_backfill'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(pending, 0);
    Ok(())
}

#[test]
fn save_populates_resume_index_before_any_resume_lookup() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut session = session("session_sqlite_save", "Persisted title");
    session.save()?;
    // No title lookup or file scan has run before this query.
    let entries = resume_entries()?;
    let entry = entries
        .get(&session.id)
        .expect("save must eagerly index resume metadata");
    assert_eq!(entry.short_name, session.short_name);
    assert_eq!(entry.title.as_deref(), Some("Persisted title"));
    assert_eq!(entry.updated_at, session.updated_at);
    Ok(())
}

#[test]
fn generic_metadata_upsert_invalidates_all_resume_fields() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut session = session("session_sqlite_invalidate", "Original title");
    session.save()?;
    assert!(resume_entries()?.contains_key(&session.id));
    let mut metadata = recent(10)?
        .into_iter()
        .find(|entry| entry.session_id == session.id)
        .unwrap();
    metadata.generated_title = Some("Metadata-only change".into());
    upsert(&metadata)?;
    assert!(!resume_entries()?.contains_key(&session.id));
    with_connection(|connection| {
        let fields: (Option<String>, Option<String>, Option<String>) = connection.query_row(
            "SELECT resume_short_name, resume_fingerprint, resume_updated_at
             FROM recent_sessions WHERE session_id = ?1",
            [&session.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(fields, (None, None, None));
        Ok(())
    })?;
    // A subsequent real session save makes the row usable again.
    session.save()?;
    assert!(resume_entries()?.contains_key(&session.id));
    Ok(())
}

#[test]
fn malformed_fingerprint_does_not_discard_other_resume_entries() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut healthy = session("session_sqlite_healthy", "Healthy title");
    let mut corrupt = session("session_sqlite_corrupt", "Corrupt title");
    healthy.save()?;
    corrupt.save()?;
    for malformed in ["not json", "{\"snapshot\":123}", "null"] {
        with_connection(|connection| {
            connection.execute(
                "UPDATE recent_sessions SET resume_fingerprint = ?2 WHERE session_id = ?1",
                params![corrupt.id, malformed],
            )?;
            Ok(())
        })?;
        let entries = resume_entries()?;
        assert!(
            entries.contains_key(&healthy.id),
            "bad row must not poison valid rows"
        );
        assert!(
            !entries.contains_key(&corrupt.id),
            "invalid fingerprint: {malformed}"
        );
    }
    Ok(())
}

#[test]
fn malformed_timestamp_does_not_discard_other_resume_entries() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut healthy = session("session_timestamp_healthy", "Healthy title");
    let mut corrupt = session("session_timestamp_corrupt", "Corrupt title");
    healthy.save()?;
    corrupt.save()?;
    for malformed in [Some("not a timestamp"), Some(""), None] {
        with_connection(|connection| {
            connection.execute(
                "UPDATE recent_sessions SET resume_updated_at = ?2 WHERE session_id = ?1",
                params![corrupt.id, malformed],
            )?;
            Ok(())
        })?;
        let entries = resume_entries()?;
        assert!(entries.contains_key(&healthy.id));
        assert!(!entries.contains_key(&corrupt.id));
    }
    // Skipped rows remain recoverable from the authoritative snapshot.
    assert_eq!(
        crate::session::find_session_by_name_or_id("Corrupt title")?,
        corrupt.id
    );
    assert!(resume_entries()?.contains_key(&corrupt.id));
    Ok(())
}

#[test]
fn concurrent_schema_migrations_are_idempotent() -> Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("index.sqlite3");
    // Initialize WAL before racing the additive migrations themselves.
    let connection = Connection::open(&path)?;
    connection.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE recent_sessions (
             session_id TEXT PRIMARY KEY NOT NULL,
             working_dir TEXT, generated_title TEXT, custom_title TEXT,
             todo_title TEXT, updated_at_ms INTEGER NOT NULL,
             last_active_at_ms INTEGER
         );",
    )?;
    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    let connection = open_at(&path)?;
                    assert!(recent_with(&connection, 1)?.is_empty());
                    Ok::<_, anyhow::Error>(())
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("migration worker panicked")?;
        }
        Ok::<_, anyhow::Error>(())
    })?;
    Ok(())
}

#[test]
fn resume_title_precedence_excludes_todo_title() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut session = session("session_sqlite_titles", "Generated resume title");
    session.saved = true;
    session.save_label = Some("Saved resume label".into());
    session.custom_title = Some("Custom resume title".into());
    session.save()?;
    for (custom, saved, label, expected) in [
        (
            Some("Custom resume title"),
            true,
            Some("Saved resume label"),
            Some("Custom resume title"),
        ),
        (
            None,
            true,
            Some("Saved resume label"),
            Some("Saved resume label"),
        ),
        (
            None,
            false,
            Some("Ignored unsaved label"),
            Some("Generated resume title"),
        ),
        (Some("  "), true, Some("  "), Some("Generated resume title")),
    ] {
        session.custom_title = custom.map(str::to_owned);
        session.saved = saved;
        session.save_label = label.map(str::to_owned);
        session.save()?;
        with_connection(|connection| {
            connection.execute(
                "UPDATE recent_sessions SET todo_title = 'Todo-only forbidden resume title'
                 WHERE session_id = ?1",
                [&session.id],
            )?;
            Ok(())
        })?;
        assert_eq!(resume_entries()?[&session.id].title.as_deref(), expected);
    }
    assert!(
        crate::session::find_session_by_name_or_id("Todo-only forbidden resume title").is_err()
    );
    assert_eq!(
        crate::session::find_session_by_name_or_id("Generated resume title")?,
        session.id
    );
    Ok(())
}

#[test]
fn metadata_only_row_is_backfilled_by_resume_file_scan() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut session = session("session_sqlite_backfill", "Backfill unique title");
    session.save()?;
    let metadata = recent(10)?
        .into_iter()
        .find(|entry| entry.session_id == session.id)
        .unwrap();
    upsert(&metadata)?;
    assert!(resume_entries()?.is_empty());
    assert_eq!(
        crate::session::find_session_by_name_or_id("Backfill unique title")?,
        session.id
    );
    assert_eq!(
        resume_entries()?[&session.id].title.as_deref(),
        Some("Backfill unique title")
    );
    Ok(())
}

#[test]
fn resume_timestamp_roundtrip_preserves_nanoseconds() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut session = session("session_sqlite_precision", "Precise title");
    session.save()?;
    session.updated_at = chrono::DateTime::parse_from_rfc3339("2026-10-29T12:34:56.123456789Z")?
        .with_timezone(&chrono::Utc);
    crate::storage::write_json_fast(&crate::session::session_path(&session.id)?, &session)?;
    upsert_session(&session)?;
    assert_eq!(
        resume_entries()?[&session.id].updated_at,
        session.updated_at
    );
    Ok(())
}

/// A database created before the `is_debug` column existed carries rows the
/// ALTER TABLE would default to non-debug. The migration must re-read each
/// row's session file so closed debug sessions keep their flag instead of
/// resurfacing as normal conversations.
#[test]
fn is_debug_migration_backfills_existing_rows_from_snapshots() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut debug_session = session("session_sqlite_debug_backfill", "Debug session");
    debug_session.is_debug = true;
    debug_session.save()?;
    let mut normal_session = session("session_sqlite_normal_backfill", "Normal session");
    normal_session.save()?;
    // Rewrite the index without is_debug, simulating a database written by
    // an older build. The shared in-process connection already has the new
    // schema (save() opened it), so exercise the migration through open_at
    // like the old-schema test does.
    let index_path = crate::storage::jcode_dir()?.join("session-metadata-v1.sqlite3");
    {
        let connection = Connection::open(&index_path)?;
        connection.execute_batch(
            "CREATE TABLE recent_sessions_old AS SELECT * FROM recent_sessions;
             DROP TABLE recent_sessions;
             CREATE TABLE recent_sessions (
                 session_id TEXT PRIMARY KEY NOT NULL,
                 working_dir TEXT,
                 generated_title TEXT,
                 custom_title TEXT,
                 todo_title TEXT,
                 updated_at_ms INTEGER NOT NULL,
                 last_active_at_ms INTEGER
             );
             INSERT INTO recent_sessions (session_id, generated_title, updated_at_ms)
             SELECT session_id, generated_title, updated_at_ms FROM recent_sessions_old;
             DROP TABLE recent_sessions_old;",
        )?;
    }
    let connection = open_at(&index_path)?;
    let entries = recent_with(&connection, 10)?;
    let debug_entry = entries
        .iter()
        .find(|entry| entry.session_id == debug_session.id)
        .unwrap();
    assert!(
        debug_entry.is_debug,
        "pre-migration debug session must stay flagged as debug"
    );
    let normal_entry = entries
        .iter()
        .find(|entry| entry.session_id == normal_session.id)
        .unwrap();
    assert!(
        !normal_entry.is_debug,
        "pre-migration normal session must stay non-debug"
    );
    Ok(())
}

/// An interrupted backfill (crash after the schema transaction committed but
/// before the flag UPDATEs landed) must retry on the next open: the pending
/// marker row keeps the backfill armed, and a completed backfill clears it.
#[test]
fn interrupted_is_debug_backfill_retries_on_next_open() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut debug_session = session("session_sqlite_debug_retry", "Debug session");
    debug_session.is_debug = true;
    debug_session.save()?;
    let index_path = crate::storage::jcode_dir()?.join("session-metadata-v1.sqlite3");
    {
        // Simulate the crash: the is_debug column was added by an interrupted
        // previous run (every row still carries the DEFAULT 0 value) and the
        // marker says pending. Rewrite the table without is_debug first,
        // because save()'s connection already migrated the shared schema.
        let connection = Connection::open(&index_path)?;
        connection.execute_batch(
            "CREATE TABLE recent_sessions_old AS SELECT * FROM recent_sessions;
             DROP TABLE recent_sessions;
             CREATE TABLE recent_sessions (
                 session_id TEXT PRIMARY KEY NOT NULL,
                 working_dir TEXT,
                 generated_title TEXT,
                 custom_title TEXT,
                 todo_title TEXT,
                 updated_at_ms INTEGER NOT NULL,
                 last_active_at_ms INTEGER
             );
             INSERT INTO recent_sessions (session_id, generated_title, updated_at_ms)
             SELECT session_id, generated_title, updated_at_ms FROM recent_sessions_old;
             DROP TABLE recent_sessions_old;
             ALTER TABLE recent_sessions ADD COLUMN is_debug INTEGER NOT NULL DEFAULT 0;
             CREATE TABLE IF NOT EXISTS session_index_migration_state (
                 key TEXT PRIMARY KEY NOT NULL,
                 pending INTEGER NOT NULL DEFAULT 1
             );
             INSERT INTO session_index_migration_state (key, pending)
             VALUES ('is_debug_backfill', 1)
             ON CONFLICT(key) DO UPDATE SET pending = 1;",
        )?;
    }
    let connection = open_at(&index_path)?;
    let entries = recent_with(&connection, 10)?;
    let debug_entry = entries
        .iter()
        .find(|entry| entry.session_id == debug_session.id)
        .unwrap();
    assert!(
        debug_entry.is_debug,
        "the pending marker must make the next open retry the backfill"
    );
    let pending: i64 = connection.query_row(
        "SELECT pending FROM session_index_migration_state
         WHERE key = 'is_debug_backfill'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(pending, 0, "a finished retry must clear the marker");
    // Reopening after completion must not re-read or break anything.
    drop(open_at(&index_path)?);
    Ok(())
}

/// The backfill read must prefer the journal's newest is_debug over the
/// snapshot: large sessions persist metadata-only saves in the journal.
#[test]
fn is_debug_backfill_applies_journal_overrides() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut debug_session = session("session_sqlite_debug_journal", "Journal session");
    debug_session.save()?;
    let snapshot_path = crate::session::session_path(&debug_session.id)?;
    let journal_path = crate::session::session_journal_path(&debug_session.id)?;
    // The snapshot says non-debug (the DEFAULT a fresh ALTER would give it);
    // a metadata-only journal save flipped it to debug. The stub deserializer
    // only reads meta.is_debug, so a minimal journal entry is enough.
    std::fs::write(
        &journal_path,
        "{\"meta\":{\"is_debug\":true}}\n{\"meta\":{\"is_debug\":true}}\n",
    )?;
    let flag = read_session_is_debug(&snapshot_path).expect("snapshot + journal readable");
    assert!(flag, "the journal's is_debug must override the snapshot's");
    // And the journal-less path keeps the snapshot value.
    std::fs::remove_file(&journal_path)?;
    let flag = read_session_is_debug(&snapshot_path).expect("snapshot readable");
    assert!(!flag, "without a journal the snapshot flag stands");
    Ok(())
}

#[test]
fn stale_backfill_cannot_overwrite_a_newer_save() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = HomeGuard::set(home.path());
    let mut current = session("session_sqlite_race", "Old backfill title");
    current.save()?;
    let older = Session::load_startup_stub(&current.id)?;
    let fingerprint = SessionFingerprint::read(&crate::session::session_path(&current.id)?)
        .expect("saved snapshot fingerprint");
    current.rename_title(Some("New title saved during backfill".into()));
    current.save()?;
    backfill_resume_session(&older, &fingerprint)?;
    assert_eq!(
        resume_entries()?[&current.id].title.as_deref(),
        current.display_title()
    );
    assert_eq!(recent(1)?[0].custom_title, current.custom_title);
    Ok(())
}
