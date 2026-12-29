use super::*;

#[test]
fn completed_remote_round_is_split_with_its_text() {
    let mut text = "Looking.".to_string();
    let mut calls = vec![
        ToolCall {
            id: "a".into(),
            name: "bash".into(),
            input: serde_json::json!({"command": "ls"}),
            intent: None,
            thought_signature: None,
        },
        ToolCall {
            id: "b".into(),
            name: "bash".into(),
            input: serde_json::json!({}),
            intent: None,
            thought_signature: None,
        },
    ];
    let mut results = std::collections::HashMap::new();
    results.insert("a".to_string(), ("out".to_string(), false));
    let (assistant, user) =
        take_relayed_round(&mut text, &mut calls, &mut results, |_, _| {}).expect("round");
    assert!(text.is_empty());
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "b");
    assert!(matches!(&assistant[0], ContentBlock::Text { text, .. } if text == "Looking."));
    assert!(matches!(&assistant[1], ContentBlock::ToolUse { id, .. } if id == "a"));
    assert!(
        matches!(&user[0], ContentBlock::ToolResult { tool_use_id, content, .. } if tool_use_id == "a" && content == "out")
    );
    assert!(take_relayed_round(&mut text, &mut calls, &mut results, |_, _| {}).is_none());
}

#[test]
fn relayed_rounds_never_fold_even_when_folding_is_on() {
    // Folding is enabled with a live ledger, yet a relayed round must keep
    // its content verbatim: the tool ran elsewhere and fold_expand cannot
    // resolve a ref stored under this machine's ledger.
    let _env = crate::storage::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    let prev_home = crate::env::var_os("JCODE_HOME");
    let prev_folding = crate::env::var_os("JCODE_OUTPUT_FOLDING");
    crate::env::set_var("JCODE_HOME", tmp.path());
    crate::env::set_var("JCODE_OUTPUT_FOLDING", "1");
    crate::config::invalidate_config_cache();
    let mut text = String::new();
    let mut calls = vec![ToolCall {
        id: "fold".into(),
        name: "bash".into(),
        input: serde_json::json!({"command": "ls"}),
        intent: None,
        thought_signature: None,
    }];
    let mut results = std::collections::HashMap::new();
    let redundant = "WARN connection refused on port 5432, retrying\n".repeat(100);
    results.insert("fold".to_string(), (redundant.clone(), false));
    let (_, user) = take_relayed_round(&mut text, &mut calls, &mut results, |_, _| {})
        .expect("round with one finished call");
    assert!(
        matches!(&user[0], ContentBlock::ToolResult { content, .. } if content == &redundant),
        "relayed content must stay verbatim, no fold ref"
    );
    match prev_home {
        Some(prev) => crate::env::set_var("JCODE_HOME", prev),
        None => crate::env::remove_var("JCODE_HOME"),
    }
    match prev_folding {
        Some(prev) => crate::env::set_var("JCODE_OUTPUT_FOLDING", prev),
        None => crate::env::remove_var("JCODE_OUTPUT_FOLDING"),
    }
    crate::config::invalidate_config_cache();
}
