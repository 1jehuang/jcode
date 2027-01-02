use super::*;

#[test]
fn opencode_db_search_preserves_escaped_paths_and_quotes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opencode.db");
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
    let path = dir.path().join("opencode.db");
    text_type_fixture(&path);
    let before = std::fs::read(&path).unwrap();
    let mut reads = vec![
        load_messages(&path, "mixed", None),
        load_messages(&path, "mixed", Some(1)),
        load_preview_messages(&path, "mixed"),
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
