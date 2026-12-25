use super::*;

fn thinking(sig: &str) -> ApiContentBlock {
    ApiContentBlock::Thinking {
        thinking: "summary".into(),
        signature: sig.into(),
    }
}

fn text(t: &str) -> ApiContentBlock {
    ApiContentBlock::Text {
        text: t.into(),
        cache_control: None,
    }
}

fn msg(role: &str, content: Vec<ApiContentBlock>) -> ApiMessage {
    ApiMessage {
        role: role.into(),
        content,
    }
}

fn thinking_count(messages: &[ApiMessage]) -> usize {
    messages
        .iter()
        .flat_map(|m| &m.content)
        .filter(|b| matches!(b, ApiContentBlock::Thinking { .. }))
        .count()
}

const ERR: &str = "anthropic api error (400 bad request): {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"messages.1.content.0: invalid `signature` in `thinking` block\"}}";

#[test]
fn detects_signature_rejection_only() {
    assert!(is_invalid_thinking_signature_error(ERR));
    assert!(!is_invalid_thinking_signature_error(
        "400 bad request: prompt is too long"
    ));
}

#[test]
fn strips_up_to_rejected_message_and_keeps_later_reasoning() {
    let mut messages = vec![
        msg("user", vec![text("hi")]),
        msg("assistant", vec![thinking("old"), text("a")]),
        msg("user", vec![text("next")]),
        msg("assistant", vec![thinking("new"), text("b")]),
    ];
    assert!(strip_rejected_thinking(&mut messages, ERR, false));
    assert_eq!(thinking_count(&messages), 1);
    assert!(matches!(
        messages[3].content[0],
        ApiContentBlock::Thinking { .. }
    ));
    assert!(matches!(&messages[1].content[0], ApiContentBlock::Text { text, .. } if text == "a"));
}

#[test]
fn falls_back_to_stripping_everything_and_never_leaves_empty_messages() {
    let mut messages = vec![
        msg("user", vec![text("hi")]),
        msg("assistant", vec![thinking("only")]),
    ];
    assert!(strip_rejected_thinking(
        &mut messages,
        "invalid signature in thinking",
        false
    ));
    assert_eq!(thinking_count(&messages), 0);
    assert!(!messages[1].content.is_empty());
    assert!(!strip_rejected_thinking(&mut messages, ERR, false));
}

#[test]
fn many_rejected_messages_recover_within_two_repairs() {
    // Ten assistant turns signed by another model: the first repair is
    // partial, the second must leave a clean request.
    let mut messages = Vec::new();
    for i in 0..10 {
        messages.push(msg("user", vec![text("q")]));
        messages.push(msg(
            "assistant",
            vec![thinking(&format!("old{i}")), text("a")],
        ));
    }
    assert!(strip_rejected_thinking(&mut messages, ERR, false));
    assert_eq!(thinking_count(&messages), 9);
    let next = "400 bad request: messages.3.content.0: invalid `signature` in `thinking` block";
    assert!(strip_rejected_thinking(&mut messages, next, true));
    assert_eq!(thinking_count(&messages), 0);
    assert!(messages.iter().all(|m| !m.content.is_empty()));
}
