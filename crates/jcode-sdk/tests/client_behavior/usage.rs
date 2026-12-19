use super::*;
use jcode_sdk::UsagePricingStatus::{Metered, Partial, Unpriced};
use jcode_sdk::{CacheWriteTtls, Usage, UsagePricingStatus};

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
                    prompt_tokens: Some(15),
                    cache_read_input: Some(2),
                    cache_creation_input: Some(3),
                    cache_write_ttls: Some(WRITES),
                    pricing: Some(Metered { nanos: u64::MAX }),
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
    assert_eq!(usage.prompt_tokens, Some(15));
    assert_eq!(usage.cache_read_input, Some(2));
    assert_eq!(usage.cache_creation_input, Some(3));
    assert_eq!(usage.cache_write_ttls, Some(WRITES));
    assert_eq!(usage.pricing, Some(Metered { nanos: u64::MAX }));
}

fn latest_usage(counts: (u64, u64), latest: Option<UsagePricingStatus>) -> Usage {
    let client = fake_harness(move |frame, writer| {
        if let ApiRequest::SendMessage { session_id, .. } = &frame.request {
            push(
                ApiEvent::MessageAccepted {
                    session_id: session_id.clone(),
                },
                writer,
            );
            for ((input, output), prompt_tokens, cache_read_input, cache_creation_input, pricing) in [
                (
                    (10, 5),
                    Some(15),
                    Some(2),
                    Some(3),
                    Some(Metered { nanos: 9 }),
                ),
                (counts, None, None, None, latest),
            ] {
                push(
                    ApiEvent::TokenUsage {
                        session_id: session_id.clone(),
                        input,
                        output,
                        prompt_tokens,
                        cache_read_input,
                        cache_creation_input,
                        cache_write_ttls: cache_creation_input.map(|five_minutes| CacheWriteTtls {
                            five_minutes,
                            one_hour: 0,
                        }),
                        pricing,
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
    client
        .run("s1", "hi", Default::default())
        .expect("the turn must complete")
        .usage
        .expect("usage")
}

#[test]
fn run_usage_replaces_previous_cache_counters_and_pricing() {
    for (counts, latest) in [
        ((20, 5), Some(Metered { nanos: 0 })),
        ((20, 5), Some(Unpriced)),
        ((20, 5), Some(Partial)),
        ((20, 5), None),
        // A silent final response displaces both counters and the receipt.
        ((0, 0), Some(Partial)),
    ] {
        let usage = latest_usage(counts, latest);
        assert_eq!((usage.input, usage.output), counts);
        assert_eq!(usage.prompt_tokens, None);
        assert_eq!(usage.cache_read_input, None);
        assert_eq!(usage.cache_creation_input, None);
        assert_eq!(usage.cache_write_ttls, None);
        assert_eq!(usage.pricing, latest);
    }
}

#[test]
fn history_response_stats_keep_complete_turn_totals_distinct_from_unknown() {
    let client = fake_harness(|frame, writer| {
        let ApiRequest::GetHistory { session_id, .. } = &frame.request else {
            panic!("expected history request")
        };
        let wire = serde_json::json!({"v":1, "reply_to":frame.id, "ev":"history", "session_id":session_id,
        "messages":[
            {"role":"assistant","content":"old","response_stats":{"input_tokens":2,"output_tokens":1}},
            {"role":"assistant","content":"zero","response_stats":{"input_tokens":0,"output_tokens":0,
                "prompt_tokens":0,"metered_cost_nanos":"0"}},
            {"role":"assistant","content":"priced","response_stats":{"input_tokens":5,"output_tokens":3,
                "prompt_tokens":8,"metered_cost_nanos":"18446744073709551615"}}
        ]});
        writeln!(writer, "{wire}").expect("history frame");
    });
    let messages = client.get_history("s1").expect("history");
    let totals: Vec<_> = messages
        .iter()
        .map(|row| {
            let stats: &jcode_sdk::ResponseStats = row.response_stats.as_ref().expect("stats");
            (stats.prompt_tokens, stats.metered_cost_nanos)
        })
        .collect();
    assert_eq!(
        totals,
        [(None, None), (Some(0), Some(0)), (Some(8), Some(u64::MAX))]
    );
}
