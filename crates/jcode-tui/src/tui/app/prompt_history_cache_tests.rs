use super::*;

#[test]
fn prompt_history_inactive_cache_bounds_large_and_empty_sessions() {
    let mut app = super::super::tests::create_test_app();
    for index in 0..12 {
        app.activate_prompt_history(&format!("large-{index}"));
        app.persisted_prompt_history = Some(vec!["x".repeat(8 * 1024 * 1024)]);
    }
    let cached = &app.prompt_history_scope.sessions;
    let bytes: usize = cached
        .values()
        .map(|(history, _)| {
            history.capacity() * std::mem::size_of::<String>()
                + history.iter().map(String::capacity).sum::<usize>()
        })
        .sum();
    assert!(bytes <= MAX_PERSISTED_BYTES, "cached {bytes} bytes");
    for index in 0..100 {
        app.activate_prompt_history(&format!("empty-{index}"));
    }
    assert!(app.prompt_history_scope.sessions.len() <= 8);
}

#[test]
fn prompt_history_cached_target_survives_cache_eviction() {
    let mut app = super::super::tests::create_test_app();
    app.activate_prompt_history("target");
    app.persisted_prompt_history = Some(vec!["target prompt".to_string()]);
    app.activate_prompt_history("cold");
    app.persisted_prompt_history = Some(vec!["x".repeat(16 * 1024 * 1024)]);
    app.activate_prompt_history("source");
    app.persisted_prompt_history = Some(vec!["y".repeat(16 * 1024 * 1024)]);
    app.input = "unsent draft".to_string();
    app.cursor_pos = 6;
    app.activate_prompt_history("target");
    assert_eq!(
        app.persisted_prompt_history.as_ref().unwrap(),
        &["target prompt"]
    );
    assert_eq!((&*app.input, app.cursor_pos), ("unsent draft", 6));
    assert!(app.prompt_history_scope.sessions.len() <= 1);
}

fn exercise_prompt_history_pending_eviction(backfill: bool) {
    use std::sync::mpsc;
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("original.jsonl");
    append_to_path(&path, "known anchor");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .unwrap();
    lock.lock().unwrap();
    let (tx, rx) = mpsc::channel();
    let target = path.clone();
    let worker = std::thread::spawn(move || {
        let mut app = super::super::tests::create_test_app();
        app.session.id = "original".into();
        app.prompt_history_scope.persistence_test_path = Some(target.clone());
        app.activate_prompt_history("original");
        app.adopt_prompt_history_display();
        if backfill {
            app.replace_display_messages(vec![
                crate::tui::DisplayMessage::user("missing older"),
                crate::tui::DisplayMessage::user("known anchor"),
            ]);
            app.merged_prompt_history();
        } else {
            app.record_prompt_history("missing first");
            app.record_prompt_history("missing second");
            app.record_prompt_history("missing first");
        }
        // A rewind removed these rows: the transcript cannot repair recall.
        app.replace_display_messages(Vec::new());
        app.prompt_history_scope.persistence_test_path = None;
        for index in 0..12 {
            app.activate_prompt_history(&format!("other-{index}"));
        }
        let evicted = !app.prompt_history_scope.sessions.contains_key("original");
        app.prompt_history_scope.persistence_test_path = Some(target.clone());
        app.activate_prompt_history("original");
        let history = app.merged_prompt_history();
        app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
        let recalled = app.input.clone();
        app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
            .unwrap();
        for ch in "missing".chars() {
            app.handle_key(KeyCode::Char(ch), KeyModifiers::NONE)
                .unwrap();
        }
        let matches = app.prompt_history_search.as_ref().unwrap().matches.clone();
        tx.send((evicted, history, recalled, matches, load_from_path(&target)))
            .unwrap();
        drop(app);
    });
    let observed = rx.recv_timeout(Duration::from_secs(10));
    drop(lock);
    worker.join().unwrap();
    let (evicted, history, recalled, matches, disk_while_locked) = observed.unwrap();
    assert!(evicted, "regression must exercise a real cache miss");
    assert_eq!(disk_while_locked, ["known anchor"]);
    let expected = if backfill {
        vec!["missing older", "known anchor"]
    } else {
        vec!["known anchor", "missing second", "missing first"]
    };
    assert_eq!(
        load_from_path(&path),
        expected,
        "accepted writes must drain"
    );
    assert_eq!(
        history, expected,
        "eviction lost accepted prompt-history writes"
    );
    assert_eq!(recalled, *expected.last().unwrap());
    assert_eq!(matches.len(), if backfill { 1 } else { 2 });
}

#[test]
fn prompt_history_pending_submissions_survive_cache_eviction() {
    exercise_prompt_history_pending_eviction(false);
}

#[test]
fn prompt_history_pending_backfill_survives_cache_eviction() {
    exercise_prompt_history_pending_eviction(true);
}

#[cfg(unix)]
#[test]
fn prompt_history_partial_backfill_failure_preserves_order_on_retry() {
    const CHILD_PATH: &str = "JCODE_PARTIAL_BACKFILL_TEST_PATH";
    let a = "A".repeat(128);
    let b = "B".repeat(128);
    let older = "older".repeat(340);
    let snapshot = vec![older, "missing middle".repeat(40), a.clone(), b.clone()];
    if let Some(path) = jcode_env::var_os(CHILD_PATH) {
        assert!(append_snapshot_to_path(Path::new(&path), &snapshot).is_none());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("partial.jsonl");
    append_to_path(&path, &a);
    append_to_path(&path, &b);
    let original = std::fs::read(&path).unwrap();
    let child = jcode_env::command("bash")
        .args(["--noprofile", "--norc", "-c",
            "trap '' XFSZ; ulimit -f 2 || exit; exec \"$@\"", "backfill-test"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "tui::app::prompt_history::cache_tests::prompt_history_partial_backfill_failure_preserves_order_on_retry", "--nocapture"])
        .env_remove("POSIXLY_CORRECT")
        .env(CHILD_PATH, &path)
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    let after_failure = std::fs::read(&path).unwrap();
    let retried = append_snapshot_to_path(&path, &snapshot).unwrap();
    assert_eq!(retried, snapshot, "retry changed saved prompt order");
    assert_eq!(
        after_failure, original,
        "failed write changed the last good journal"
    );
    assert_eq!(load_from_path(&path), snapshot);
    let mut app = super::super::tests::create_test_app();
    app.session.id = "partial".into();
    app.prompt_history_scope.persistence_test_path = Some(path.clone());
    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(app.input, b);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn prompt_history_cached_activation_observes_another_process() {
    const CHILD_PATH: &str = "JCODE_EXTERNAL_PROMPT_TEST_PATH";
    if let Some(path) = jcode_env::var_os(CHILD_PATH) {
        append_to_path(Path::new(&path), "external latest prompt");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.jsonl");
    append_to_path(&path, "original anchor");
    let mut app = super::super::tests::create_test_app();
    app.session.id = "original".into();
    app.prompt_history_scope.persistence_test_path = Some(path.clone());
    app.activate_prompt_history("original");
    app.adopt_prompt_history_display();
    app.replace_display_messages(vec![DisplayMessage::user("original anchor")]);
    app.prompt_history_scope.persistence_test_path = None;
    app.session.id = "other".into();
    app.activate_prompt_history("other");
    let revision = app.prompt_history_scope.writer.revision();
    let child = jcode_env::command(std::env::current_exe().unwrap())
        .args(["--exact", "tui::app::prompt_history::cache_tests::prompt_history_cached_activation_observes_another_process", "--nocapture"])
        .env(CHILD_PATH, &path)
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    assert_eq!(app.prompt_history_scope.writer.revision(), revision);
    // The returned transcript is rewound, so only disk can supply the missing prompt.
    app.replace_display_messages(Vec::new());
    app.prompt_history_scope.persistence_test_path = Some(path.clone());
    app.session.id = "original".into();
    app.activate_prompt_history("original");
    app.adopt_prompt_history_display();
    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    let recalled = app.input.clone();
    app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
        .unwrap();
    for ch in "external".chars() {
        app.handle_key(KeyCode::Char(ch), KeyModifiers::NONE)
            .unwrap();
    }
    assert_eq!(
        app.prompt_history_search.as_ref().unwrap().matches,
        ["external latest prompt"]
    );
    assert_eq!(recalled, "external latest prompt");
    assert_eq!(
        app.merged_prompt_history(),
        ["original anchor", "external latest prompt"]
    );
    assert_eq!(
        load_from_path(&path),
        ["original anchor", "external latest prompt"]
    );
    let mut fresh = super::super::tests::create_test_app();
    fresh.session.id = "original".into();
    fresh.prompt_history_scope.persistence_test_path = Some(path);
    fresh.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(fresh.input, "external latest prompt");
}

#[test]
fn prompt_history_atomic_backfill_keeps_encoded_byte_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("escaped.jsonl");
    let older = "\\".repeat(MAX_PERSISTED_BYTES / 4);
    let newest = "\"".repeat(MAX_PERSISTED_BYTES / 4);
    append_snapshot_to_path(&path, &[older, newest.clone()]).unwrap();
    let bytes = std::fs::metadata(&path).unwrap().len();
    assert!(
        bytes <= MAX_PERSISTED_BYTES as u64,
        "journal uses {bytes} bytes"
    );
    assert_eq!(
        bytes,
        serde_json::to_string(&newest).unwrap().len() as u64 + 1
    );
    assert_eq!(load_from_path(&path), [newest]);
}

#[test]
fn prompt_history_recovers_backup_for_missing_primary_recall() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    append_to_path(&path, "older prompt");
    append_to_path(&path, "newer prompt");
    std::fs::rename(&path, path.with_extension("bak")).unwrap();
    assert_eq!(load_from_path(&path), ["older prompt", "newer prompt"]);
}

#[test]
fn prompt_history_recovers_backup_before_appending_or_backfilling() {
    for backfill in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        append_to_path(&path, "older prompt");
        append_to_path(&path, "newer prompt");
        std::fs::rename(&path, path.with_extension("bak")).unwrap();
        if backfill {
            assert_eq!(
                append_snapshot_to_path(&path, &["historical prompt".into()]).unwrap(),
                ["historical prompt", "older prompt", "newer prompt"]
            );
        } else {
            append_to_path(&path, "latest prompt");
            assert_eq!(
                load_from_path(&path),
                ["older prompt", "newer prompt", "latest prompt"]
            );
        }
        assert!(path.is_file());
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("older prompt")
        );
    }
}

#[test]
fn prompt_history_primary_wins_over_backup_and_first_write_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    assert!(load_from_path(&path).is_empty());
    append_to_path(&path, "primary prompt");
    std::fs::write(path.with_extension("bak"), "\"stale backup\"\n").unwrap();
    assert_eq!(load_from_path(&path), ["primary prompt"]);
    append_to_path(&path, "latest prompt");
    assert_eq!(load_from_path(&path), ["primary prompt", "latest prompt"]);
    std::fs::write(&path, "").unwrap();
    assert!(load_from_path(&path).is_empty());
    append_to_path(&path, "after clear");
    assert_eq!(load_from_path(&path), ["after clear"]);
}
