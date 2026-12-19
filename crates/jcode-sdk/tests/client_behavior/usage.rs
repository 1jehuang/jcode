use super::*;
use jcode_sdk::CacheWriteTtls;

/// `run` collects one turn: text, reasoning, tool calls, usage. The turn ends
/// on `turn_done` rather than on the stream closing.
#[test]
fn run_collects_one_turn() {
    const WRITES: CacheWriteTtls = CacheWriteTtls {
        five_minutes: 1,
        one_hour: 2,
    };
    let client = fake_harness(|frame, writer| {
        if let ApiRequest::SendMessage { session_id, .. } = &frame.request {
            let s = session_id.clone();
            push(
                ApiEvent::MessageAccepted {
                    session_id: s.clone(),
                },
                writer,
            );
            push(
                ApiEvent::ReasoningDelta {
                    session_id: s.clone(),
                    text: "thinking".to_string(),
                },
                writer,
            );
            push(
                ApiEvent::TextDelta {
                    message_id: None,
                    session_id: s.clone(),
                    text: "hello ".to_string(),
                },
                writer,
            );
            push(
                ApiEvent::ToolDone {
                    session_id: s.clone(),
                    call_id: "c1".to_string(),
                    name: "bash".to_string(),
                    output: "ok".to_string(),
                    error: None,
                },
                writer,
            );
            push(
                ApiEvent::TextDelta {
                    message_id: None,
                    session_id: s.clone(),
                    text: "world".to_string(),
                },
                writer,
            );
            push(
                ApiEvent::TokenUsage {
                    session_id: s.clone(),
                    input: 10,
                    output: 5,
                    cache_read_input: Some(2),
                    cache_creation_input: Some(3),
                    cache_write_ttls: Some(WRITES),
                    effective_budget: None,
                },
                writer,
            );
            push(
                ApiEvent::TurnDone {
                    session_id: s,
                    success: None,
                    stop_reason: None,
                    pending_soft_interrupts: None,
                },
                writer,
            );
        }
    });

    let turn = client
        .run("s1", "hi", Default::default())
        .expect("the turn must complete");
    assert_eq!(turn.text, "hello world");
    assert_eq!(turn.final_text, "hello world");
    assert!(turn.messages.is_empty());
    assert_eq!(turn.reasoning, "thinking");
    assert_eq!(turn.tool_calls.len(), 1);
    assert_eq!(turn.tool_calls[0].name, "bash");
    let usage = turn.usage.expect("usage");
    assert_eq!(usage.input, 10);
    assert_eq!(usage.output, 5);
    assert_eq!(usage.cache_read_input, Some(2));
    assert_eq!(usage.cache_creation_input, Some(3));
    assert_eq!(usage.cache_write_ttls, Some(WRITES));
}

#[test]
fn run_usage_is_latest_call_and_does_not_retain_previous_cache_counters() {
    let client = fake_harness(|frame, writer| {
        if let ApiRequest::SendMessage { session_id, .. } = &frame.request {
            for (input, cache_read_input, cache_creation_input) in
                [(10, Some(2), Some(3)), (20, None, None)]
            {
                push(
                    ApiEvent::TokenUsage {
                        session_id: session_id.clone(),
                        input,
                        output: 5,
                        cache_read_input,
                        cache_creation_input,
                        cache_write_ttls: cache_creation_input.map(|five_minutes| CacheWriteTtls {
                            five_minutes,
                            one_hour: 0,
                        }),
                        effective_budget: None,
                    },
                    writer,
                );
            }
            push(
                ApiEvent::TurnDone {
                    session_id: session_id.clone(),
                    success: None,
                    stop_reason: None,
                    pending_soft_interrupts: None,
                },
                writer,
            );
        }
    });
    let usage = client
        .run("s1", "hi", Default::default())
        .expect("the turn must complete")
        .usage
        .expect("usage");
    assert_eq!(usage.input, 20);
    assert_eq!(usage.output, 5);
    assert_eq!(usage.cache_read_input, None);
    assert_eq!(usage.cache_creation_input, None);
    assert_eq!(usage.cache_write_ttls, None);
}
