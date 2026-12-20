use super::*;
use crate::protocol::{Request, ServerEvent};
use crate::tui::backend::RemoteConnection;
use tokio::io::{AsyncBufReadExt, BufReader};

#[test]
fn ordinary_switches_do_not_accept_source_catalogs_or_source_identity() {
    with_temp_jcode_home(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for mode in ["resume", "same", "clear"] {
            let mut app = create_test_app();
            app.is_remote = true;
            app.set_remote_prompt_history_session("journal-source");
            app.record_prompt_history("source prompt");
            let target = if mode == "same" {
                "journal-source"
            } else {
                "journal-target"
            };
            runtime.block_on(async {
                let mut remote = RemoteConnection::dummy();
                remote.set_session_id("journal-source".into());
                remote.mark_history_loaded();
                let (reader, _writer) = remote.take_dummy_peer().unwrap().into_split();
                let mut reader = BufReader::new(reader);
                let catalog_id = remote.request_model_catalog().await.unwrap();
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert!(matches!(serde_json::from_str::<Request>(&line).unwrap(), Request::GetModelCatalog { id, .. } if id == catalog_id));
                if mode == "clear" { app.clear_session(&mut remote).await.unwrap(); }
                else { app.resume_session(&mut remote, target).await.unwrap(); }
                line.clear();
                reader.read_line(&mut line).await.unwrap();
                let request = serde_json::from_str::<Request>(&line).unwrap();
                let id = match request { Request::ResumeSession { id, .. } | Request::Clear { id } => id, other => panic!("{other:?}") };
                app.record_prompt_history("buffered during switch");
                let catalog: ServerEvent = serde_json::from_value(serde_json::json!({
                    "type":"history", "id": catalog_id, "session_id":"journal-source",
                    "messages":[], "mcp_servers":[], "skills":[], "available_models":["future-model"]
                })).unwrap();
                app.handle_server_event(catalog.clone(), &mut remote);
                assert_eq!(app.prompt_history_scope.switch_request, Some(id), "{mode}");
                assert!(app.merged_prompt_history().is_empty(), "{mode}");
                if mode != "same" {
                    app.handle_server_event(ServerEvent::SessionId { session_id:"journal-source".into() }, &mut remote);
                    assert_eq!(app.prompt_history_scope.switch_request, Some(id), "{mode}");
                }
                app.handle_server_event(ServerEvent::SessionId { session_id:target.into() }, &mut remote);
                assert!(app.prompt_history_scope.switch_request.is_none());
                assert_eq!(app.remote_session_id.as_deref(), Some(target));
                assert!(app.merged_prompt_history().contains(&"buffered during switch".into()));
                if mode != "same" {
                    // A catalog requested before the switch can also finish after SessionId.
                    app.handle_server_event(catalog, &mut remote);
                    assert_eq!(app.remote_session_id.as_deref(), Some(target));
                    assert!(app.merged_prompt_history().contains(&"buffered during switch".into()));
                    app.set_remote_prompt_history_session("journal-source");
                    assert_eq!(app.merged_prompt_history(), ["source prompt"]);
                }
            });
        }
    });
}

#[test]
fn large_journals_bound_disk_and_recall_while_keeping_complete_recent_prompts() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("history.jsonl");
    let mut app = create_test_app();
    let mut last = String::new();
    for i in 0..14 {
        let text = format!("{i}:{}", "界".repeat(1024 * 1024 - 10));
        assert!(text.len() < super::super::input::MAX_SUBMITTED_TEXT_BYTES);
        super::super::prompt_history::append_to_path(&path, &text);
        app.record_prompt_history(&text);
        last = text;
    }
    assert!(
        std::fs::metadata(&path).unwrap().len() <= 32 * 1024 * 1024,
        "journal bytes must be bounded, not just its number of entries"
    );
    let loaded = super::super::prompt_history::load_from_path(&path);
    assert_eq!(loaded.last(), Some(&last));
    assert!(!loaded.first().unwrap().starts_with("0:"));
    let recall = app.merged_prompt_history();
    assert_eq!(recall.last(), Some(&last));
    assert!(recall.iter().map(String::len).sum::<usize>() <= 32 * 1024 * 1024);
}

#[test]
fn large_journal_compaction_failure_preserves_history_without_growing_on_retry() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("history.jsonl");
    std::fs::write(
        &path,
        format!("\"{}\"\n\"kept\"\n", "x".repeat(32 * 1024 * 1024)),
    )
    .unwrap();
    let original_len = std::fs::metadata(&path).unwrap().len();
    let blocked = path.with_extension("jsonl.tmp");
    std::fs::create_dir(&blocked).unwrap();
    for _ in 0..2 {
        super::super::prompt_history::append_to_path(&path, "new");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), original_len);
        assert_eq!(
            super::super::prompt_history::load_from_path(&path),
            ["kept"]
        );
    }
    std::fs::remove_dir(blocked).unwrap();
    super::super::prompt_history::append_to_path(&path, "new");
    assert_eq!(
        super::super::prompt_history::load_from_path(&path),
        ["kept", "new"]
    );
}
