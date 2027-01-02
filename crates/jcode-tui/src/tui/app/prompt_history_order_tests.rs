use super::*;
#[test]
fn prompt_history_order_warm_recall_does_not_reload_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("warm-merge.jsonl");
    append_to_path(&path, "anchor");
    let mut app = super::super::tests::create_test_app();
    app.session.id = "original".into();
    app.prompt_history_scope.persistence_test_path = Some(path.clone());
    app.activate_prompt_history("original");
    app.persisted_prompt_history = Some(vec!["anchor".into()]);
    app.adopt_prompt_history_display();
    append_to_path(&path, "external hidden");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .unwrap();
    lock.lock().unwrap();
    app.replace_display_messages(vec![
        crate::tui::DisplayMessage::user("older"),
        crate::tui::DisplayMessage::user("anchor"),
    ]);
    app.merged_prompt_history();
    app.replace_display_messages(Vec::new());
    drop(lock);
    app.prompt_history_scope.writer.finish();
    app.prompt_history_scope.writer.before_load = Some(Box::new(|| {
        panic!("warm recall reloaded disk on the input thread")
    }));
    assert_eq!(
        app.merged_prompt_history(),
        ["older", "anchor", "external hidden"]
    );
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
        .args(["--exact", "tui::app::prompt_history::order_tests::prompt_history_partial_backfill_failure_preserves_order_on_retry", "--nocapture"])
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
        .args(["--exact", "tui::app::prompt_history::order_tests::prompt_history_cached_activation_observes_another_process", "--nocapture"])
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
