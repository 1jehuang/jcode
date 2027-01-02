use super::*;

fn write_legacy_opencode_session(home: &Path, id: &str, title: &str, updated: i64) {
    let dir = home.join("external/.local/share/opencode/storage/session/global");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{id}.json")),
        serde_json::json!({
            "id": id,
            "title": title,
            "directory": "/tmp/oc-legacy",
            "time": {"created": updated - 10, "updated": updated}
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn opencode_sqlite_sessions_listed_in_picker() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let db = temp
        .path()
        .join("external/.local/share/opencode/opencode.db");
    drop(crate::opencode_db::fixture::standard(&db));

    let sessions = load_external_opencode_sessions(100);
    let ids: Vec<_> = sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["opencode:ses_main", "opencode:ses_old"]);
    let main = &sessions[0];
    assert_eq!(main.title, "Main task");
    assert_eq!(main.working_dir.as_deref(), Some("/tmp/oc-main"));
    assert_eq!(main.provider_key.as_deref(), Some("anthropic"));
    assert_eq!(main.model.as_deref(), Some("claude-x"));
    assert_eq!(main.message_count, 2);
    assert_eq!(main.last_message_time.timestamp_millis(), 3_000_000);
    assert_eq!(main.source, SessionSource::OpenCode);
    assert_eq!(
        main.resume_target,
        ResumeTarget::OpenCodeSession {
            session_id: "ses_main".to_string(),
            session_path: db.to_string_lossy().to_string(),
        }
    );

    let preview = crate::tui::session_picker::SessionPicker::load_external_preview_for_target(
        main.resume_target.clone(),
        main.external_path.clone(),
    )
    .expect("preview")
    .messages;
    let got: Vec<_> = preview
        .iter()
        .map(|m| (m.role.as_str(), m.content.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("user", "hello opencode"),
            ("assistant", "hi from assistant")
        ]
    );
}

#[test]
fn opencode_legacy_limit_applies_after_database_ownership_filter() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let db = temp
        .path()
        .join("external/.local/share/opencode/opencode.db");
    let f = crate::opencode_db::fixture::Fixture::create(&db);
    f.session(
        "archived",
        None,
        "Archived",
        "/tmp",
        "p",
        "m",
        9_000,
        Some(10_000),
    )
    .session(
        "child",
        Some("parent"),
        "Child",
        "/tmp",
        "p",
        "m",
        8_000,
        None,
    );
    // Older legacy-only rows must survive even when every newer candidate is DB-owned.
    write_legacy_opencode_session(temp.path(), "legacy-old", "Older", 2_000);
    write_legacy_opencode_session(temp.path(), "legacy-new", "Newer", 3_000);
    write_legacy_opencode_session(temp.path(), "archived", "Stale archived", 9_000);
    write_legacy_opencode_session(temp.path(), "child", "Stale child", 8_000);
    let root = temp
        .path()
        .join("external/.local/share/opencode/storage/session/global");
    for (id, seconds) in [
        ("legacy-old", 1),
        ("legacy-new", 2),
        ("archived", 4),
        ("child", 3),
    ] {
        File::options()
            .write(true)
            .open(root.join(format!("{id}.json")))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }
    let sessions = load_external_opencode_sessions(2);
    assert_eq!(
        sessions.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["opencode:legacy-new", "opencode:legacy-old"]
    );
    assert!(load_external_opencode_sessions(0).is_empty());
}

#[test]
fn opencode_legacy_fills_limit_across_database_owned_batches() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let db = temp
        .path()
        .join("external/.local/share/opencode/opencode.db");
    let f = crate::opencode_db::fixture::Fixture::create(&db);
    for index in 0..505 {
        let id = format!("archived-{index}");
        f.session(&id, None, "Archived", "/tmp", "p", "m", 9_000, Some(10_000));
        write_legacy_opencode_session(temp.path(), &id, "Stale archived", 9_000);
    }
    write_legacy_opencode_session(temp.path(), "legacy-only", "Keep", 2_000);
    let sessions = load_external_opencode_sessions(1);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "opencode:legacy-only");
}

#[test]
fn opencode_sqlite_and_legacy_json_are_merged_and_deduped() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let db = temp
        .path()
        .join("external/.local/share/opencode/opencode.db");
    drop(crate::opencode_db::fixture::standard(&db));
    write_legacy_opencode_session(temp.path(), "ses_main", "Stale JSON title", 1_000);
    write_legacy_opencode_session(temp.path(), "ses_legacy", "Legacy only", 2_000);

    let sessions = load_external_opencode_sessions(100);
    let mut ids: Vec<_> = sessions.iter().map(|s| s.id.as_str()).collect();
    ids.sort();
    assert_eq!(
        ids,
        vec![
            "opencode:ses_legacy",
            "opencode:ses_main",
            "opencode:ses_old"
        ]
    );
    let main = sessions
        .iter()
        .find(|s| s.id == "opencode:ses_main")
        .unwrap();
    assert_eq!(main.title, "Main task", "database row must win over JSON");
}

#[test]
fn opencode_legacy_json_store_still_listed_without_db() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    write_legacy_opencode_session(temp.path(), "ses_legacy", "Legacy only", 2_000);
    let sessions = load_external_opencode_sessions(100);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].title, "Legacy only");
}

#[test]
fn opencode_sqlite_preview_shows_latest_turns_of_the_selected_session() {
    let dir = tempfile::TempDir::new().unwrap();
    let db = dir.path().join("opencode.db");
    let f = crate::opencode_db::fixture::Fixture::create(&db);
    f.session(
        "ses_long",
        None,
        "Long",
        "/tmp/long",
        "p",
        "m",
        9_000_000,
        None,
    )
    .session(
        "foreign",
        None,
        "Other",
        "/tmp/other",
        "p",
        "m",
        9_000_001,
        None,
    )
    .message("foreign", "foreign-message", "user", 1000)
    .text(
        "foreign",
        "foreign-message",
        "foreign-part",
        "foreign-conversation",
    );
    for i in 1..=55 {
        let msg = format!("msg_{i:03}");
        let role = if i % 2 == 1 { "user" } else { "assistant" };
        f.message("ses_long", &msg, role, i * 10).text(
            "ses_long",
            &msg,
            &format!("prt_{i:03}"),
            &format!("turn-{i}-marker"),
        );
    }
    let target = ResumeTarget::OpenCodeSession {
        session_id: "ses_long".into(),
        session_path: db.to_string_lossy().into(),
    };
    let preview = crate::tui::session_picker::SessionPicker::load_external_preview_for_target(
        target,
        Some(db.to_string_lossy().into()),
    )
    .expect("preview");
    let text: Vec<&str> = preview
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect();
    assert!(
        text.contains(&"turn-55-marker"),
        "latest turn missing: {text:?}"
    );
    assert!(
        !text.contains(&"turn-1-marker"),
        "oldest turn shown: {text:?}"
    );
    assert!(!text.contains(&"foreign-conversation"));
    assert_eq!(
        text.last(),
        Some(&"turn-55-marker"),
        "must stay oldest-first"
    );
}

fn sqlite_search_ids(
    picker: &mut crate::tui::session_picker::SessionPicker,
    query: &str,
) -> Vec<String> {
    picker.search_query = query.into();
    picker.rebuild_items();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        picker.poll_transcript_search();
        if !picker.transcript_search.pending() {
            break;
        }
        assert!(Instant::now() < deadline, "search stalled");
        std::thread::sleep(Duration::from_millis(1));
    }
    picker
        .visible_session_iter()
        .map(|s| s.id.clone())
        .collect()
}

#[test]
fn opencode_sqlite_transcript_search_is_session_scoped_and_sees_wal_updates() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let db = temp
        .path()
        .join("external/.local/share/opencode/opencode.db");
    let f = crate::opencode_db::fixture::Fixture::create(&db);
    f.0.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    for id in ["session_one", "session_two"] {
        f.session(
            id,
            None,
            "Conversation",
            "/tmp/sqlite-picker",
            "p",
            "m",
            9_000_000,
            None,
        );
        for i in 0..55 {
            let msg = format!("{id}_msg{i:03}");
            f.message(id, &msg, "user", i).text(
                id,
                &msg,
                &format!("{id}_part{i:03}"),
                if id == "session_one" && i == 0 {
                    "sqliteisolationplatypus Kubernetes"
                } else {
                    "ordinary later text"
                },
            );
        }
    }
    let sessions = load_external_opencode_sessions(100);
    let mut picker = crate::tui::session_picker::SessionPicker::new(sessions);
    assert_eq!(
        sqlite_search_ids(&mut picker, "sqliteisolationplatypus"),
        vec!["opencode:session_one"]
    );
    assert_eq!(
        sqlite_search_ids(&mut picker, "kubernetes"),
        vec!["opencode:session_one"]
    );
    assert!(sqlite_search_ids(&mut picker, "walrefreshplatypus").is_empty());
    f.message("session_two", "wal_new", "user", 1000).text(
        "session_two",
        "wal_new",
        "wal_part",
        "walrefreshplatypus",
    );
    sqlite_search_ids(&mut picker, "ordinary");
    assert_eq!(
        sqlite_search_ids(&mut picker, "walrefreshplatypus"),
        vec!["opencode:session_two"]
    );
    assert_eq!(
        sqlite_search_ids(&mut picker, "sqliteisolationplatypus"),
        vec!["opencode:session_one"]
    );
}

#[test]
fn opencode_sqlite_merging_caps_results_and_does_not_revive_archived_children() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let db = temp
        .path()
        .join("external/.local/share/opencode/opencode.db");
    drop(crate::opencode_db::fixture::standard(&db));
    for id in ["ses_child", "ses_arch", "ses_legacy"] {
        write_legacy_opencode_session(temp.path(), id, "Legacy copy", 8_000_000);
    }
    let sessions = load_external_opencode_sessions(100);
    let ids: Vec<_> = sessions.iter().map(|s| s.id.as_str()).collect();
    assert!(ids.contains(&"opencode:ses_legacy"));
    assert!(
        !ids.contains(&"opencode:ses_child") && !ids.contains(&"opencode:ses_arch"),
        "{ids:?}"
    );
    assert!(load_external_opencode_sessions(2).len() <= 2);
    assert!(load_external_opencode_sessions(0).is_empty());
    std::fs::write(&db, "corrupt-sqlite").unwrap();
    assert!(
        load_external_opencode_sessions(100)
            .iter()
            .any(|s| s.id == "opencode:ses_legacy")
    );
}

#[test]
fn opencode_sqlite_fuzzy_search_keeps_user_evidence_above_tool_output() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let db = temp
        .path()
        .join("external/.local/share/opencode/opencode.db");
    let f = crate::opencode_db::fixture::Fixture::create(&db);
    f.session(
        "user_session",
        None,
        "Conversation",
        "/tmp/sqlite-picker",
        "p",
        "m",
        1000,
        None,
    )
    .message("user_session", "user_message", "user", 100)
    .text("user_session", "user_message", "user_part", "rarecobalt")
    .session(
        "tool_session",
        None,
        "Conversation",
        "/tmp/sqlite-picker",
        "p",
        "m",
        9000,
        None,
    )
    .message("tool_session", "tool_message", "assistant", 100)
    .part(
        "tool_session",
        "tool_message",
        "tool_part",
        serde_json::json!({"type":"tool", "state":{"output":"rarecobalt"}}),
    );
    let mut picker =
        crate::tui::session_picker::SessionPicker::new(load_external_opencode_sessions(100));
    for query in ["rarecobalt", "rarecobatl"] {
        let ids = sqlite_search_ids(&mut picker, query);
        assert_eq!(
            ids.first().map(String::as_str),
            Some("opencode:user_session"),
            "{query}: {ids:?}"
        );
        assert!(ids.contains(&"opencode:tool_session".into()));
    }
}

#[test]
fn opencode_sqlite_deep_tool_json_does_not_hide_later_user_turns() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
    let db = temp
        .path()
        .join("external/.local/share/opencode/opencode.db");
    let f = crate::opencode_db::fixture::Fixture::create(&db);
    f.session(
        "deep",
        None,
        "Conversation",
        "/tmp/sqlite",
        "p",
        "m",
        3000,
        None,
    )
    .message("deep", "early", "assistant", 100)
    .part(
        "deep",
        "early",
        "part",
        serde_json::json!({"type":"tool", "state":{"input":{},"output":""}}),
    )
    .message("deep", "later", "user", 200)
    .text("deep", "later", "later_part", "laterplatypus");
    let deep = format!(
        "{{\"type\":\"tool\",\"state\":{{\"input\":{}0{}}}}}",
        "[".repeat(150),
        "]".repeat(150)
    );
    f.0.execute("UPDATE part SET data=?1 WHERE id='part'", [&deep])
        .unwrap();
    let mut picker =
        crate::tui::session_picker::SessionPicker::new(load_external_opencode_sessions(100));
    assert_eq!(
        sqlite_search_ids(&mut picker, "laterplatypus"),
        vec!["opencode:deep"]
    );
}

#[test]
fn opencode_sqlite_preview_retains_bounded_latest_text() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("opencode.db");
    let f = crate::opencode_db::fixture::Fixture::create(&db);
    f.session(
        "bounded",
        None,
        "Conversation",
        "/tmp/sqlite",
        "p",
        "m",
        3000,
        None,
    );
    for i in 0..50 {
        let msg = format!("message_{i:03}");
        f.message("bounded", &msg, "user", i).text(
            "bounded",
            &msg,
            &format!("part_{i:03}"),
            &format!("turn-{i}-marker {}", "界".repeat(22000)),
        );
    }
    let target = ResumeTarget::OpenCodeSession {
        session_id: "bounded".into(),
        session_path: db.to_string_lossy().into(),
    };
    let preview = crate::tui::session_picker::SessionPicker::load_external_preview_for_target(
        target,
        Some(db.to_string_lossy().into()),
    )
    .unwrap();
    assert!(preview.messages.len() <= 40);
    assert!(
        preview
            .messages
            .iter()
            .all(|m| m.content.len() <= 16 * 1024)
    );
    assert!(
        preview
            .messages
            .iter()
            .map(|m| m.content.len())
            .sum::<usize>()
            <= 128 * 1024
    );
    assert!(
        preview
            .messages
            .last()
            .unwrap()
            .content
            .contains("turn-49-marker")
    );
    assert!(
        !preview
            .messages
            .iter()
            .any(|m| m.content.contains("turn-0-marker"))
    );
}
