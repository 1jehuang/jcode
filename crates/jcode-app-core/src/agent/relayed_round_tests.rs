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
        take_relayed_round("relay-test", &mut text, &mut calls, &mut results, |_, _| {})
            .expect("round");
    assert!(text.is_empty());
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "b");
    assert!(matches!(&assistant[0], ContentBlock::Text { text, .. } if text == "Looking."));
    assert!(matches!(&assistant[1], ContentBlock::ToolUse { id, .. } if id == "a"));
    assert!(
        matches!(&user[0], ContentBlock::ToolResult { tool_use_id, content, .. } if tool_use_id == "a" && content == "out")
    );
    assert!(
        take_relayed_round("relay-test", &mut text, &mut calls, &mut results, |_, _| {}).is_none()
    );
}
