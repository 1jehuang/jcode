use super::*;
use crate::session::StoredTokenUsage;

fn assistant_message(
    id: &str,
    input_tokens: u64,
    output_tokens: u64,
    prompt_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
) -> crate::session::StoredMessage {
    crate::session::StoredMessage {
        id: id.to_string(),
        role: Role::Assistant,
        content: Default::default(),
        display_role: None,
        timestamp: None,
        tool_duration_ms: None,
        token_usage: Some(StoredTokenUsage {
            prompt_tokens,
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
            request_elapsed_ms: None,
            partial: false,
            response_only: false,
            unpriced: false,
            metered_cost_nanos: None,
        }),
    }
}

#[test]
fn sums_assistant_usage_only_from_the_turn_start() {
    let messages = vec![
        assistant_message("before", 100, 20, Some(100), Some(30), Some(4)),
        crate::session::StoredMessage {
            id: "user".to_string(),
            role: Role::User,
            content: Default::default(),
            display_role: None,
            timestamp: None,
            tool_duration_ms: None,
            token_usage: None,
        },
        assistant_message("first", 10, 2, Some(12), Some(3), None),
        assistant_message("second", 20, 4, Some(25), Some(5), Some(7)),
    ];

    let usage = turn_token_usage_after(&messages, 1).expect("turn usage");
    assert_eq!(usage.prompt_tokens, Some(37));
    assert_eq!(usage.input_tokens, 30);
    assert_eq!(usage.output_tokens, 6);
    assert_eq!(usage.cache_read_input_tokens, Some(8));
    assert_eq!(usage.cache_creation_input_tokens, None);
}

#[test]
fn missing_partial_or_overflowing_round_cannot_make_a_complete_turn() {
    let mut messages = [
        assistant_message("first", 10, 1, Some(10), Some(0), Some(0)),
        assistant_message("second", 0, 2, None, Some(0), Some(0)),
    ];
    let totals = turn_token_usage_after(&messages, 0).unwrap();
    assert_eq!(totals.prompt_tokens, None);
    assert_eq!(totals.cache_creation_input_tokens, Some(0));
    assert_eq!((totals.input_tokens, totals.output_tokens), (10, 3));

    messages[1].token_usage.as_mut().unwrap().partial = true;
    assert_eq!(turn_token_usage_after(&messages, 0), None);
    messages[1].token_usage = None;
    assert_eq!(turn_token_usage_after(&messages, 0), None);
    messages[1] = assistant_message("overflow", u64::MAX, 0, None, None, None);
    assert_eq!(turn_token_usage_after(&messages, 0), None);
}

#[test]
fn response_only_history_never_supplies_turn_hook_totals() {
    let mut mirrored = assistant_message("remote", 10, 2, Some(10), Some(3), Some(0));
    mirrored.token_usage.as_mut().unwrap().response_only = true;
    let messages = [
        mirrored,
        assistant_message("local", 0, 0, Some(0), Some(0), Some(0)),
    ];
    assert_eq!(turn_token_usage_after(&messages[..1], 0), None);
    assert_eq!(turn_token_usage_after(&messages, 0), None);
    let next = turn_token_usage_after(&messages, 1).unwrap();
    assert_eq!((next.input_tokens, next.output_tokens), (0, 0));
    assert_eq!(next.prompt_tokens, Some(0));
}

#[test]
fn returns_none_without_assistant_usage() {
    let messages = vec![crate::session::StoredMessage {
        id: "user".to_string(),
        role: Role::User,
        content: Default::default(),
        display_role: None,
        timestamp: None,
        tool_duration_ms: None,
        token_usage: None,
    }];

    assert_eq!(turn_token_usage_after(&messages, 0), None);
}
