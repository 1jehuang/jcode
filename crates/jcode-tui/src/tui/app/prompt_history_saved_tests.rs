use super::*;

fn saved_backfill_refreshes_recall(cached: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saved-merge.jsonl");
    append_to_path(&path, "known anchor");
    let mut app = super::super::tests::create_test_app();
    app.session.id = "original".into();
    app.activate_prompt_history("original");
    app.persisted_prompt_history = Some(vec!["known anchor".into()]);
    app.prompt_history_scope.persistence_test_path = Some(path.clone());
    app.adopt_prompt_history_display();
    // Another client saved a prompt that is absent from the restored transcript.
    append_to_path(&path, "external hidden prompt");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .unwrap();
    lock.lock().unwrap();
    app.replace_display_messages(vec![
        crate::tui::DisplayMessage::user("older restored"),
        crate::tui::DisplayMessage::user("known anchor"),
    ]);
    app.merged_prompt_history();
    app.replace_display_messages(Vec::new());
    if cached {
        app.prompt_history_scope.persistence_test_path = None;
        app.activate_prompt_history("other");
        app.session.id = "other".into();
    }
    drop(lock);
    app.prompt_history_scope.writer.finish();
    assert_eq!(
        load_from_path(&path),
        ["older restored", "known anchor", "external hidden prompt"]
    );
    if cached {
        app.prompt_history_scope.persistence_test_path = Some(path.clone());
        app.session.id = "original".into();
        app.activate_prompt_history("original");
    }
    assert_eq!(
        app.merged_prompt_history(),
        ["older restored", "known anchor", "external hidden prompt"],
        "saved merge is missing from prompt recall"
    );
    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(app.input, "external hidden prompt");
    app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
        .unwrap();
    for ch in "external hidden".chars() {
        app.handle_key(KeyCode::Char(ch), KeyModifiers::NONE)
            .unwrap();
    }
    assert_eq!(
        app.prompt_history_search.as_ref().unwrap().matches,
        ["external hidden prompt"]
    );
}

#[test]
fn prompt_history_saved_backfill_refreshes_active_recall() {
    saved_backfill_refreshes_recall(false);
}

#[test]
fn prompt_history_saved_backfill_refreshes_cached_recall() {
    saved_backfill_refreshes_recall(true);
}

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
    assert!(bytes <= MAX_CACHED_HISTORY_BYTES, "cached {bytes} bytes");
    for index in 0..100 {
        app.activate_prompt_history(&format!("empty-{index}"));
    }
    assert!(app.prompt_history_scope.sessions.len() <= 8);
}
