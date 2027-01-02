use super::*;

fn completed_submission_during_load(after_read: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cold-order.jsonl");
    append_to_path(&path, "seed");
    let mut app = super::super::tests::create_test_app();
    app.session.id = "original".into();
    app.prompt_history_scope.persistence_test_path = Some(path.clone());
    app.activate_prompt_history("original");
    app.persisted_prompt_history = Some(vec!["seed".into()]);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .unwrap();
    lock.lock().unwrap();
    app.record_prompt_history("local A");
    app.replace_display_messages(Vec::new());
    app.prompt_history_scope.persistence_test_path = None;
    for index in 0..12 {
        app.activate_prompt_history(&format!("other-{index}"));
    }
    let evicted = !app.prompt_history_scope.sessions.contains_key("original");
    let destination = path.clone();
    let hook = Box::new(move || {
        drop(lock);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !load_from_path(&destination)
            .iter()
            .any(|text| text == "local A")
        {
            assert!(
                std::time::Instant::now() < deadline,
                "first writer did not save A"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        append_to_path(&destination, "external B");
    });
    if after_read {
        app.prompt_history_scope.writer.after_load = Some(hook);
    } else {
        app.prompt_history_scope.writer.before_load = Some(hook);
    }
    app.prompt_history_scope.persistence_test_path = Some(path.clone());
    // Let the actual Up handler perform the first cold load; another recall could mask the race.
    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    let recalled = app.persisted_prompt_history.clone().unwrap();
    let newest = app.input.clone();
    app.prompt_history_scope.writer.finish();
    assert!(evicted, "must exercise a real cache miss");
    assert_eq!(load_from_path(&path), ["seed", "local A", "external B"]);
    assert_eq!(
        recalled,
        ["seed", "local A", "external B"],
        "completed prompt replay changed saved recency"
    );
    assert_eq!(newest, "external B");
}

#[test]
fn prompt_history_order_completion_before_cold_read() {
    completed_submission_during_load(false);
}

#[test]
fn prompt_history_order_completion_after_cold_read() {
    completed_submission_during_load(true);
}

fn failed_repeat(evict: bool, recover: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("failed-repeat.jsonl");
    append_to_path(&path, "A");
    append_to_path(&path, "B");
    let mut app = super::super::tests::create_test_app();
    app.session.id = "original".into();
    app.prompt_history_scope.persistence_test_path = Some(path.clone());
    app.activate_prompt_history("original");
    app.persisted_prompt_history = Some(vec!["A".into(), "B".into()]);
    let lock_path = path.with_extension("lock");
    std::fs::remove_file(&lock_path).unwrap();
    std::fs::create_dir(&lock_path).unwrap();
    app.record_prompt_history("A");
    app.prompt_history_scope.writer.finish();
    assert_eq!(load_from_path(&path), ["A", "B"]);
    if evict {
        app.prompt_history_scope.persistence_test_path = None;
        for index in 0..12 {
            app.activate_prompt_history(&format!("other-{index}"));
        }
        app.prompt_history_scope.persistence_test_path = Some(path.clone());
        app.activate_prompt_history("original");
    }
    if recover {
        std::fs::remove_dir(&lock_path).unwrap();
        app.record_prompt_history("C");
        app.prompt_history_scope.writer.finish();
    }
    let expected = if recover {
        vec!["B", "A", "C"]
    } else {
        vec!["B", "A"]
    };
    assert_eq!(
        app.merged_prompt_history(),
        expected,
        "refresh undid an unsaved repeated prompt"
    );
    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(app.input, *expected.last().unwrap());
    if recover {
        assert_eq!(
            load_from_path(&path),
            expected,
            "recovery lost accepted FIFO order"
        );
    }
}

#[test]
fn prompt_history_order_failed_repeat_stays_newest() {
    failed_repeat(false, false);
}

#[test]
fn prompt_history_order_failed_repeat_survives_eviction() {
    failed_repeat(true, false);
}

#[test]
fn prompt_history_order_failed_repeat_retries_before_later_write() {
    failed_repeat(false, true);
}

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
