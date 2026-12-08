use super::*;

fn fixture_path(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("opencode.db")
}

#[test]
fn opencode_db_metadata_skips_invalid_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture_path(&dir);
    let db = fixture::standard(&path);
    for model in [
        None,
        Some("{"),
        Some(r#"{"providerID":null,"id":null}"#),
        Some(r#"{"providerID":17,"id":false}"#),
        Some(r#"{"providerID":{},"id":[]}"#),
    ] {
        db.0.execute(
            "UPDATE session SET model = ?1 WHERE id = 'ses_main'",
            [model],
        )
        .unwrap();
        let before = std::fs::read(&path).unwrap();
        let sessions = list_sessions(&path, 10).expect("damaged metadata must not hide sessions");
        assert_eq!(sessions.len(), 2);
        let session = load_session(&path, "ses_main").unwrap().unwrap();
        assert_eq!(session.provider_id, None);
        assert_eq!(session.model_id, None);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn opencode_db_retention_skips_malformed_json_before_caps() {
    for broken_message in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture_path(&dir);
        let db = fixture::standard(&path);
        if broken_message {
            db.message("ses_main", "bad", "user", 300).text(
                "ses_main",
                "bad",
                "bad_part",
                "not a valid turn",
            );
            db.0.execute("UPDATE message SET data = '{' WHERE id = 'bad'", [])
                .unwrap();
        } else {
            db.text("ses_main", "msg_b", "bad_part", "unused");
            db.0.execute("UPDATE part SET data = '{' WHERE id = 'bad_part'", [])
                .unwrap();
        }
        drop(db);
        let before = std::fs::read(&path).unwrap();
        let retained = load_import_messages(&path, "ses_main", 1, 1024, 256)
            .expect("damaged JSON must not discard the retained tail");
        assert_eq!(retained.messages.len(), 1);
        assert_eq!(retained.messages[0].text, "hi from assistant");
        assert_eq!(retained.omitted, 1);
        let preview = load_messages(&path, "ses_main", Some(1)).unwrap();
        assert_eq!(preview.len(), 1);
        assert_eq!(preview[0].text, "hi from assistant");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn opencode_db_part_ownership_precedes_history_and_import_caps() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture_path(&dir);
    let db = fixture::standard(&path);
    db.text("ses_old", "msg_b", "aaa_foreign", &"FOREIGN ".repeat(1000));
    drop(db);
    let before = std::fs::read(&path).unwrap();
    for include_tools in [false, true] {
        let messages = load_search_messages(&path, "ses_main", include_tools).unwrap();
        assert_eq!(messages.len(), 2);
        assert!(
            messages
                .iter()
                .all(|message| !message.text.contains("FOREIGN"))
        );
    }
    let retained = load_import_messages(&path, "ses_main", 1, 1024, 256).unwrap();
    assert_eq!(retained.messages.len(), 1);
    assert_eq!(retained.messages[0].text, "hi from assistant");
    assert_eq!(retained.omitted, 1);
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn opencode_db_prefilter_preserves_unicode_case_matches() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = fixture_path(&dir);
    let f = fixture::Fixture::create(&path);
    for (id, text) in [
        ("ses_unicode", "Kubernetes deployment"),
        ("ses_ascii", "unrelated chatter"),
    ] {
        f.session(id, None, "Chat", "/tmp/c", "p", "m", 3_000_000, None)
            .message(id, id, "user", 100)
            .text(id, id, id, text);
    }
    drop(f);
    let ids = vec!["ses_unicode".to_string(), "ses_ascii".to_string()];
    let terms = vec!["kubernetes".to_string(), "deployment".to_string()];
    for include_tools in [false, true] {
        let matched = sessions_matching_terms(&path, &ids, &terms, 2, include_tools).unwrap();
        assert!(
            matched.contains("ses_unicode"),
            "Unicode case matches must survive the prefilter"
        );
        assert!(
            !matched.contains("ses_ascii"),
            "ASCII-only nonmatches should still be filtered"
        );
    }
}

#[test]
fn opencode_db_prefilter_preserves_escaped_unicode_tool_output() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = fixture_path(&dir);
    let f = fixture::Fixture::create(&path);
    f.session(
        "ses_tool", None, "Chat", "/tmp/c", "p", "m", 3_000_000, None,
    )
    .message("ses_tool", "msg", "assistant", 100)
    .part(
        "ses_tool",
        "msg",
        "prt",
        serde_json::json!({"type": "tool", "state": {"output": "Kubernetes"}}),
    );
    f.0.execute(
        "UPDATE part SET data = replace(data, ?1, ?2)",
        rusqlite::params!["K", r"\u212a"],
    )
    .unwrap();
    drop(f);
    let ids = vec!["ses_tool".to_string()];
    let terms = vec!["kubernetes".to_string()];
    assert!(
        sessions_matching_terms(&path, &ids, &terms, 1, true)
            .unwrap()
            .contains("ses_tool")
    );
    assert!(
        sessions_matching_terms(&path, &ids, &terms, 1, false)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn opencode_db_lists_top_level_unarchived_by_recency() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = fixture_path(&dir);
    drop(fixture::standard(&path));
    let sessions = list_sessions(&path, 50).unwrap();
    let ids: Vec<_> = sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["ses_main", "ses_old"]);
    let main = &sessions[0];
    assert_eq!(main.provider_id.as_deref(), Some("anthropic"));
    assert_eq!(main.model_id.as_deref(), Some("claude-x"));
    assert_eq!(main.directory.as_deref(), Some("/tmp/oc-main"));
    assert_eq!(main.title.as_deref(), Some("Main task"));
    assert_eq!(main.message_count, 2);
    assert_eq!(main.updated_at.timestamp_millis(), 3_000_000);
    assert_eq!(list_sessions(&path, 1).unwrap().len(), 1);
}

#[test]
fn opencode_db_messages_keep_only_real_text_parts_in_order() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = fixture_path(&dir);
    drop(fixture::standard(&path));
    let messages = load_messages(&path, "ses_main", None).unwrap();
    let got: Vec<_> = messages
        .iter()
        .map(|m| (m.role.as_str(), m.text.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("user", "hello opencode"),
            ("assistant", "hi from assistant")
        ]
    );
    let preview = load_messages(&path, "ses_main", Some(1)).unwrap();
    assert_eq!(preview.len(), 1);
    assert!(load_session(&path, "ses_main").unwrap().is_some());
    assert!(load_session(&path, "nope").unwrap().is_none());
}

#[test]
fn opencode_db_opens_wal_db_without_shm() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = fixture_path(&dir);
    {
        let f = fixture::standard(&path);
        f.0.pragma_update(None, "journal_mode", "WAL").unwrap();
    }
    let shm = dir.path().join("opencode.db-shm");
    let _ = std::fs::remove_file(&shm);
    let _ = std::fs::remove_file(dir.path().join("opencode.db-wal"));
    assert!(!shm.exists());
    let sessions = list_sessions(&path, 50).unwrap();
    assert_eq!(sessions.len(), 2);
    assert!(!shm.exists(), "reader must not create -shm");
}

// Copy only a checkpointed main file and its subsequently committed WAL.
// The detached owner directory has no live connection and deliberately no SHM.
fn committed_wal_without_shm(dir: &tempfile::TempDir) -> PathBuf {
    let source = dir.path().join("writer.db");
    let f = fixture::Fixture::create(&source);
    f.0.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    f.0.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    f.0.execute_batch("BEGIN;").unwrap();
    f.session("ses_wal", None, "WAL task", "/tmp/c", "p", "m", 3000, None)
        .message("ses_wal", "msg_wal", "user", 100)
        .text("ses_wal", "msg_wal", "prt_wal", "committed WAL text");
    f.0.execute_batch("COMMIT;").unwrap();
    let owner = dir.path().join("owner %?# 日本語");
    std::fs::create_dir(&owner).unwrap();
    let path = owner.join(DB_FILE_NAME);
    std::fs::copy(&source, &path).unwrap();
    std::fs::copy(
        dir.path().join("writer.db-wal"),
        owner.join("opencode.db-wal"),
    )
    .unwrap();
    assert!(
        std::fs::metadata(owner.join("opencode.db-wal"))
            .unwrap()
            .len()
            > 0
    );
    assert!(!owner.join("opencode.db-shm").exists());
    // Baseline witness: the old immutable path succeeds but silently loses data.
    let stale = Connection::open_with_flags(
        format!("file:{}?mode=ro&immutable=1", uri_escape(&path)),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .unwrap();
    assert_eq!(
        stale
            .query_row("SELECT COUNT(*) FROM session", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        stale
            .query_row("SELECT COUNT(*) FROM message", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    path
}

fn owner_files(path: &Path) -> Vec<(std::ffi::OsString, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name(), std::fs::read(entry.path()).unwrap())
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

#[test]
fn opencode_db_public_readers_reject_committed_wal_without_shm() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = committed_wal_without_shm(&dir);
    let errors = [
        list_sessions(&path, 50).unwrap_err(),
        load_session(&path, "ses_wal").unwrap_err(),
        load_messages(&path, "ses_wal", None).unwrap_err(),
        load_search_messages(&path, "ses_wal", true).unwrap_err(),
        sessions_matching_terms(&path, &["ses_wal".into()], &["committed".into()], 1, false)
            .unwrap_err(),
    ];
    for error in errors {
        assert!(
            error
                .to_string()
                .contains("nonempty WAL prevents immutable reading"),
            "{error}"
        );
    }
}

#[test]
fn opencode_db_rejected_wal_read_leaves_owner_files_unchanged() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = committed_wal_without_shm(&dir);
    let before = owner_files(&path);
    let _ = list_sessions(&path, 50);
    let _ = load_session(&path, "ses_wal");
    let _ = load_messages(&path, "ses_wal", None);
    assert_eq!(owner_files(&path), before);
}

#[test]
fn opencode_db_checkpointed_wal_accepts_empty_sidecar_with_escaped_unicode_path() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("opencode %?# 日本語.db");
    let f = fixture::standard(&path);
    f.0.pragma_update(None, "journal_mode", "WAL").unwrap();
    drop(f);
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    std::fs::write(Path::new(&wal), []).unwrap();
    let before = owner_files(&path);
    assert_eq!(list_sessions(&path, 50).unwrap().len(), 2);
    assert_eq!(load_messages(&path, "ses_main", None).unwrap().len(), 2);
    assert_eq!(owner_files(&path), before);
}

#[test]
fn opencode_db_public_importers_propagate_committed_wal_error_without_saving() {
    let _guard = crate::storage::lock_test_env();
    let dir = tempfile::TempDir::new().unwrap();
    struct HomeGuard(Option<std::ffi::OsString>);
    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => crate::env::set_var("JCODE_HOME", value),
                None => crate::env::remove_var("JCODE_HOME"),
            }
        }
    }
    let _home = HomeGuard(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", dir.path());
    let snapshot = committed_wal_without_shm(&dir);
    let path = db_path().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::copy(&snapshot, &path).unwrap();
    std::fs::copy(
        snapshot.parent().unwrap().join("opencode.db-wal"),
        path.parent().unwrap().join("opencode.db-wal"),
    )
    .unwrap();
    let before = owner_files(&path);

    for error in [
        crate::import::import_opencode_session("ses_wal").unwrap_err(),
        crate::import::import_external_resume_id("ses_wal").unwrap_err(),
    ] {
        assert!(
            error
                .to_string()
                .contains("nonempty WAL prevents immutable reading"),
            "{error}"
        );
    }
    assert_eq!(owner_files(&path), before);
    assert!(crate::session::Session::load("imported_opencode_ses_wal").is_err());
}

/// Live check against a copy of a real OpenCode database. Run with
/// `OPENCODE_DB_LIVE=/path/to/copy/opencode.db cargo test -p jcode-base --lib -- --ignored opencode_db_live`.
#[test]
#[ignore]
fn opencode_db_live_snapshot() {
    let Some(path) = jcode_env::var_os("OPENCODE_DB_LIVE").map(PathBuf::from) else {
        return;
    };
    let start = std::time::Instant::now();
    let sessions = list_sessions(&path, 10_000).unwrap();
    let list_ms = start.elapsed().as_secs_f64() * 1000.0;
    let start = std::time::Instant::now();
    let _ = list_sessions(&path, 100).unwrap();
    let list100_ms = start.elapsed().as_secs_f64() * 1000.0;
    let pick = sessions.iter().max_by_key(|s| s.message_count).unwrap();
    let start = std::time::Instant::now();
    let session = crate::import::import_opencode_db_session(&path, &pick.id).unwrap();
    let import_ms = start.elapsed().as_secs_f64() * 1000.0;
    let messages = load_messages(&path, &pick.id, None).unwrap();
    let with_text = messages
        .iter()
        .filter(|m| !m.text.trim().is_empty())
        .count();
    eprintln!(
        "LIVE listed={} list_ms={list_ms:.1} list100_ms={list100_ms:.1} session={} db_message_count={} loaded_user_assistant={} imported_messages={} with_text={} import_ms={import_ms:.1}",
        sessions.len(),
        pick.id,
        pick.message_count,
        messages.len(),
        session.messages.len(),
        with_text
    );
}

#[test]
fn large_part_scan_uses_constant_sql_work_and_borrows_the_full_payload() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture_path(&dir);
    let db = fixture::Fixture::create(&path);
    db.session("scale", None, "Scale", "/fixture", "p", "m", 1, None)
        .message("scale", "message", "user", 1);
    for (id, bytes) in [("small", 1024 * 1024), ("large", 4 * 1024 * 1024)] {
        db.text("scale", "message", id, &"x".repeat(bytes));
    }
    let mut statement =
        db.0.prepare("SELECT CAST(json_extract(data, '$.text') AS BLOB) FROM part WHERE id = ?1")
            .unwrap();
    let mut work = Vec::new();
    for (id, expected) in [("small", 1024 * 1024), ("large", 4 * 1024 * 1024)] {
        let before = statement.get_status(rusqlite::StatementStatus::VmStep);
        let mut visits = 0;
        scan_import_part(&mut statement, id, |text| {
            visits += 1;
            assert_eq!(text.len(), expected);
            assert!(text.bytes().all(|byte| byte == b'x'));
        })
        .unwrap();
        assert_eq!(
            visits, 1,
            "one extraction per scan, independent of part size"
        );
        work.push(statement.get_status(rusqlite::StatementStatus::VmStep) - before);
    }
    assert!(
        work[1] <= work[0] + 10,
        "SQL steps grew with payload: {work:?}"
    );
}

#[test]
fn opencode_db_prefilter_skips_malformed_parts_without_hiding_other_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture_path(&dir);
    let db = fixture::Fixture::create(&path);
    for (id, text) in [
        ("healthy", "needle"),
        ("mixed", "needle"),
        ("damaged", "unused"),
        ("missing", "unused"),
        ("null_text", "unused"),
        ("unrelated", "ordinary text"),
    ] {
        db.session(id, None, "Chat", "/fixture", "p", "m", 3_000_000, None)
            .message(id, id, "user", 100)
            .text(id, id, id, text);
    }
    db.text("mixed", "mixed", "mixed_bad", "unused");
    for (id, data) in [
        ("damaged", "not-json needle"),
        ("mixed_bad", "not-json needle"),
        ("missing", r#"{"type":"text"}"#),
        ("null_text", r#"{"type":"text","text":null}"#),
    ] {
        db.0.execute("UPDATE part SET data = ?1 WHERE id = ?2", [data, id])
            .unwrap();
    }
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let ids = [
        "healthy",
        "mixed",
        "damaged",
        "missing",
        "null_text",
        "unrelated",
    ]
    .map(str::to_string);
    for include_tools in [false, true] {
        let matched = sessions_matching_terms(&path, &ids, &["needle".into()], 1, include_tools)
            .expect("damaged JSON must not discard the rest of the batch");
        assert_eq!(
            matched,
            std::collections::HashSet::from(["healthy".to_string(), "mixed".to_string()])
        );
        for id in matched {
            let messages = load_search_messages(&path, &id, include_tools)
                .expect("a malformed neighboring part must not hide valid messages");
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].text, "needle");
        }
    }
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn opencode_db_preview_skips_malformed_messages_before_applying_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture_path(&dir);
    let db = fixture::standard(&path);
    db.message("ses_main", "msg_bad", "user", 300).text(
        "ses_main",
        "msg_bad",
        "prt_bad",
        "invalid message",
    );
    db.0.execute(
        "UPDATE message SET data = 'not-json' WHERE id = 'msg_bad'",
        [],
    )
    .unwrap();
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let messages = load_messages(&path, "ses_main", Some(1))
        .expect("malformed message metadata must not discard the valid preview");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].id, "msg_b");
    assert_eq!(messages[0].text, "hi from assistant");
    for include_tools in [false, true] {
        let messages = load_search_messages(&path, "ses_main", include_tools).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].text, "hello opencode");
        assert!(messages[1].text.contains("hi from assistant"));
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn opencode_db_search_preserves_escaped_paths_and_quotes() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture_path(&dir);
    let f = fixture::Fixture::create(&path);
    for (id, output) in [
        ("path", r"C:\repo"),
        ("quote", r#"say "hello""#),
        ("unicode", "日本語"),
        ("plain", "unrelated"),
    ] {
        f.session(id, None, "Chat", "/fixture", "p", "m", 3000, None)
            .message(id, id, "assistant", 100)
            .part(
                id,
                id,
                id,
                serde_json::json!({"type":"tool","state":{"output":output}}),
            );
    }
    let ids = vec![
        "path".into(),
        "quote".into(),
        "unicode".into(),
        "plain".into(),
    ];
    for (id, term) in [
        ("path", r"C:\repo"),
        ("quote", r#"say "hello""#),
        ("unicode", "日本語"),
    ] {
        let candidates = sessions_matching_terms(&path, &ids, &[term.into()], 1, true).unwrap();
        let matches: Vec<_> = candidates
            .into_iter()
            .filter(|candidate| {
                load_search_messages(&path, candidate, true)
                    .unwrap()
                    .iter()
                    .any(|message| message.text.contains(term))
            })
            .collect();
        assert_eq!(matches, vec![id.to_string()]);
        assert!(
            load_search_messages(&path, id, false)
                .unwrap()
                .iter()
                .all(|message| !message.text.contains(term))
        );
        assert!(
            sessions_matching_terms(&path, &["plain".into()], &["missing".into()], 1, true)
                .unwrap()
                .is_empty()
        );
    }
}

fn text_type_fixture(path: &Path) {
    let memory = fixture::Fixture(Connection::open_in_memory().unwrap());
    memory.0.execute_batch(fixture::SCHEMA).unwrap();
    for id in ["mixed", "control"] {
        memory
            .session(id, None, "Text types", "/fixture", "p", "m", 3000, None)
            .message(id, id, "user", 100)
            .text(id, id, &format!("a_{id}"), "healthy text");
    }
    for (index, value) in [
        serde_json::json!(17),
        serde_json::json!(true),
        serde_json::json!({}),
        serde_json::json!([]),
        serde_json::Value::Null,
    ]
    .into_iter()
    .enumerate()
    {
        memory.part(
            "mixed",
            "mixed",
            &format!("z_{index}"),
            serde_json::json!({"type":"text","text":value}),
        );
    }
    memory.message("mixed", "bad_only", "assistant", 50).part(
        "mixed",
        "bad_only",
        "bad_only",
        serde_json::json!({"type":"text","text":17}),
    );
    // Export the in-memory fixture so the actual read-only path API is exercised.
    memory
        .0
        .execute("VACUUM INTO ?1", [path.to_str().unwrap()])
        .unwrap();
}

#[test]
fn opencode_db_nonstring_text_does_not_abort_preview_or_search() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture_path(&dir);
    text_type_fixture(&path);
    let before = std::fs::read(&path).unwrap();
    let mut reads = vec![
        load_messages(&path, "mixed", None),
        load_messages(&path, "mixed", Some(1)),
    ];
    for include_tools in [false, true] {
        let ids = sessions_matching_terms(
            &path,
            &["mixed".into(), "control".into()],
            &["healthy".into()],
            1,
            include_tools,
        )
        .unwrap();
        assert_eq!(ids.len(), 2);
        reads.push(load_search_messages(&path, "mixed", include_tools));
    }
    for read in reads {
        let messages = read.expect("a non-string text part must not hide healthy history");
        let text: Vec<_> = messages
            .iter()
            .filter(|message| !message.text.is_empty())
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(text, ["healthy text"]);
    }
    assert_eq!(
        load_messages(&path, "control", Some(1)).unwrap()[0].text,
        "healthy text"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn opencode_db_nonstring_text_is_not_coerced_into_imported_history() {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let path = home.root().join("opencode.db");
    text_type_fixture(&path);
    let before = std::fs::read(&path).unwrap();
    let retained = load_import_messages(&path, "mixed", 1, 512, 128).unwrap();
    assert_eq!(retained.messages.len(), 1);
    assert_eq!(retained.messages[0].text, "healthy text");
    assert_eq!(
        retained.omitted, 0,
        "bad-only turns must not consume retention budgets"
    );
    let imported = crate::import::import_opencode_db_session(&path, "mixed").unwrap();
    assert_eq!(imported.messages.len(), 1);
    assert!(
        matches!(&imported.messages[0].content[0], crate::message::ContentBlock::Text { text, .. } if text == "healthy text")
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}
