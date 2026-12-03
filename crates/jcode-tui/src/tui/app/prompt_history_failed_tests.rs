use super::*;

fn failed_writer_path(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(format!("{name}.jsonl"));
    std::fs::create_dir(path.with_extension("lock")).unwrap();
    path
}

#[test]
fn prompt_history_failed_bound_count_keeps_latest_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let path = failed_writer_path(dir.path(), "count");
    let mut writer = PromptHistoryWriter::default();
    writer.bind(Some(path.clone()));
    for index in 0..1005 {
        writer.enqueue(PromptHistoryWrite::Submission(
            path.clone(),
            format!("prompt-{index}"),
        ));
    }
    writer.finish();
    let count = writer.failed.len();
    let (recall, _) = writer.load(&path);
    std::fs::remove_dir(path.with_extension("lock")).unwrap();
    writer.enqueue(PromptHistoryWrite::Submission(
        path.clone(),
        "after recovery".into(),
    ));
    writer.finish();
    let saved = load_from_path(&path);
    assert!(
        count <= 1000,
        "failed jobs exceeded the entry bound: {count}"
    );
    assert_eq!(recall.last().unwrap(), "prompt-1004");
    assert_eq!(saved.last().unwrap(), "after recovery");
    assert!(saved.iter().any(|entry| entry == "prompt-1004"));
}

#[test]
fn prompt_history_failed_bound_bytes_keeps_latest_payload() {
    let dir = tempfile::tempdir().unwrap();
    let path = failed_writer_path(dir.path(), "bytes");
    let mut writer = PromptHistoryWriter::default();
    for index in 0..10 {
        writer.enqueue(PromptHistoryWrite::Submission(
            path.clone(),
            format!("{index}:{}", "x".repeat(8 * 1024 * 1024)),
        ));
    }
    writer.finish();
    let bytes: usize = writer
        .failed
        .iter()
        .map(|job| match &job.write {
            PromptHistoryWrite::Submission(_, text) => text.capacity(),
            PromptHistoryWrite::Backfill(_, entries) => entries.iter().map(String::capacity).sum(),
        })
        .sum();
    let (recall, _) = writer.load(&path);
    assert!(
        bytes <= 64 * 1024 * 1024,
        "failed prompt payloads exceeded byte bound: {bytes}"
    );
    assert!(recall.last().unwrap().starts_with("9:"));
}

#[test]
fn prompt_history_failed_bound_sessions_keeps_recent_journals() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = PromptHistoryWriter::default();
    let mut latest = None;
    for index in 0..11 {
        let path = failed_writer_path(dir.path(), &format!("session-{index}"));
        writer.enqueue(PromptHistoryWrite::Submission(
            path.clone(),
            format!("session-{index}"),
        ));
        latest = Some(path);
    }
    writer.finish();
    let paths: std::collections::HashSet<_> =
        writer.failed.iter().map(|job| job.write.path()).collect();
    assert!(
        paths.len() <= 8,
        "failed journals exceeded the session bound: {}",
        paths.len()
    );
    assert_eq!(writer.load(&latest.unwrap()).0, ["session-10"]);
}

#[test]
fn prompt_history_failed_bound_captured_eviction_cannot_reappear() {
    let dir = tempfile::tempdir().unwrap();
    let path = failed_writer_path(dir.path(), "captured");
    let mut writer = PromptHistoryWriter::default();
    writer.enqueue(PromptHistoryWrite::Submission(
        path.clone(),
        "retired old prompt".into(),
    ));
    writer.finish();
    let captured = writer.capture();
    for index in 0..1005 {
        writer.enqueue(PromptHistoryWrite::Submission(
            path.clone(),
            format!("new-{index}"),
        ));
    }
    writer.finish();
    assert!(
        PromptHistoryWriter::replay(&path, Vec::new(), &captured, 0).is_empty(),
        "cold capture resurrected a job outside failed retention"
    );
    assert_eq!(writer.load(&path).0.last().unwrap(), "new-1004");
}

// Leaf-only encoded journal limit (introduced by #2490).
#[test]
fn prompt_history_failed_oversized_submission_does_not_block_normal_save() {
    for oversized in ["x".repeat(32 * 1024 * 1024), "\"".repeat(16 * 1024 * 1024)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oversized.jsonl");
        let mut app = super::super::super::tests::create_test_app();
        app.session.id = "oversized".into();
        app.prompt_history_scope.persistence_test_path = Some(path.clone());
        app.activate_prompt_history("oversized");
        app.record_prompt_history(&oversized);
        app.record_prompt_history("normal after oversized");
        app.prompt_history_scope.writer.finish();
        assert_eq!(
            load_from_path(&path),
            ["normal after oversized"],
            "permanently oversized submission poisoned later journal saves"
        );
    }
}

#[test]
fn prompt_history_failed_oversized_backfill_keeps_normal_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("oversized-backfill.jsonl");
    let mut writer = PromptHistoryWriter::default();
    writer.bind(Some(path.clone()));
    writer.enqueue(PromptHistoryWrite::Backfill(
        path.clone(),
        vec![
            "before oversized".into(),
            "\"".repeat(16 * 1024 * 1024),
            "after oversized".into(),
        ],
    ));
    writer.enqueue(PromptHistoryWrite::Submission(
        path.clone(),
        "later normal".into(),
    ));
    writer.finish();
    assert_eq!(
        load_from_path(&path),
        ["before oversized", "after oversized", "later normal"],
        "oversized backfill entry blocked valid history and later saves"
    );
    assert_eq!(
        writer.take_saved(&path).unwrap().0,
        ["before oversized", "after oversized", "later normal"],
        "saved recall snapshot must describe the actual persisted journal"
    );
}
