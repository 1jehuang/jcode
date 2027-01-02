use super::*;
use serde_json::json;

fn thinking(signature: &str) -> ApiContentBlock {
    ApiContentBlock::Thinking {
        thinking: "summary".into(),
        signature: signature.into(),
    }
}

fn text(text: &str) -> ApiContentBlock {
    ApiContentBlock::Text {
        text: text.into(),
        cache_control: None,
    }
}

fn assistant(content: Vec<ApiContentBlock>) -> ApiMessage {
    ApiMessage {
        role: "assistant".into(),
        content,
    }
}

#[test]
fn recognizes_only_rejected_thinking() {
    for rejected in [
        "messages.1.content.0: Invalid `signature` in `thinking` block",
        "messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation.",
        "messages.1.content.1: `thinking` or `redacted_thinking` blocks in the latest assistant message cannot be modified.",
    ] {
        assert!(is_rejected_thinking_error(rejected), "{rejected}");
    }
    for other in [
        "400 bad request: prompt is too long",
        "Invalid `encrypted_content` in `search_result` block",
        "adaptive thinking is not supported on this model",
        "Invalid OAuth request signature",
    ] {
        assert!(!is_rejected_thinking_error(other), "{other}");
    }
}

#[test]
fn removes_only_matching_thinking_and_never_leaves_an_empty_message() {
    let mut messages = [
        assistant(vec![thinking("old")]),
        assistant(vec![text("a"), thinking("old"), text("b")]),
        assistant(vec![thinking("new"), text("c")]),
    ];
    assert!(remove_thinking(&mut messages, |signature| signature == "old"));
    assert_eq!(
        serde_json::to_value(&messages).unwrap(),
        json!([
            {"role": "assistant", "content": [{"type": "text", "text": "[earlier reasoning]"}]},
            {"role": "assistant", "content": [
                {"type": "text", "text": "a"}, {"type": "text", "text": "b"}
            ]},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "summary", "signature": "new"},
                {"type": "text", "text": "c"}
            ]},
        ])
    );
    assert!(!remove_thinking(&mut messages, |signature| signature == "old"));
}
