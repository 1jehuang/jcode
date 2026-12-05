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
