use super::*;

#[test]
fn transport_controls_do_not_reinterpret_response_content() {
    let mut response_text = Default::default();
    let mut saw_thinking = false;
    let mut calls = HashMap::new();
    let mut completed = HashSet::new();
    let mut pending = VecDeque::new();
    let mut parse = |data: &str| {
        parse_openai_response_event(
            data,
            &mut response_text,
            &mut saw_thinking,
            &mut calls,
            &mut completed,
            &mut pending,
        )
    };
    for phrase in [
        "falling back from websockets to https transport",
        "stream disconnected before completion",
        "FALLING BACK FROM WEBSOCKETS TO HTTPS TRANSPORT",
        "tool outcome unknown: hosted turn explicitly cancelled",
    ] {
        let data =
            serde_json::json!({"type":"response.output_text.delta","delta":phrase}).to_string();
        assert!(matches!(parse(&data), Some(StreamEvent::TextDelta(text)) if text == phrase));
    }
    // Typed decoding skips the out-of-range unknown field. Even if Value
    // cannot materialize the whole frame, the error must not become EOF.
    assert!(matches!(
        parse(r#"{"type":"error","error":{"message":"tool outcome unknown: receipt missing"},"unknown":1e999}"#),
        Some(StreamEvent::Error { message, retry_after_secs: None })
            if message == jcode_provider_core::recovery::HOSTED_UNKNOWN
    ));
    assert!(parse("FALLING BACK FROM WEBSOCKETS TO HTTPS TRANSPORT").is_none());
    assert!(matches!(
        parse("stream disconnected before completion"),
        Some(StreamEvent::Error { .. })
    ));
    for data in [
        r#"{"type":"response.output_text.delta","delta":"x"} trailing"#,
        r#"{"type":"response.output_text.delta","type":"response.output_text.delta","delta":"x"}"#,
        r#"{"type":"response.output_text.delta","delta":"x","delta":"y"}"#,
        // Value rejects the overflow even though typed parsing skips unknown fields.
        r#"{"type":"response.output_text.delta","delta":"falling back from websockets to https transport","unknown":1e999}"#,
        r#"{"type":"response.output_text.delta","delta":"stream disconnected before completion","unknown":1e999}"#,
    ] {
        assert!(
            !matches!(parse(data), Some(StreamEvent::TextDelta(_))),
            "{data}"
        );
    }
    // An unknown event is not made structured by a nested/quoted event type.
    assert!(matches!(
        parse(
            r#"{"type":"ping","delta":"stream disconnected before completion","nested":{"type":"response.completed"}}"#
        ),
        Some(StreamEvent::Error { .. })
    ));
}

#[test]
fn responses_transport_activity_includes_ignored_sse_frames() {
    use futures::StreamExt;
    use futures::task::noop_waker;
    for payload in [
        ": keepalive\n\n",
        "data: {\"type\":\"response.in_progress\"}\n\n",
        "data: {\"type\":\"future.status.event\"}\n\n",
    ] {
        let input =
            futures::stream::iter([Ok(Bytes::from(payload))]).chain(futures::stream::pending());
        let mut stream = OpenAIResponsesStream::new(input);
        stream.last_transport_activity =
            std::time::Instant::now() - std::time::Duration::from_secs(300);
        let waker = noop_waker();
        let mut cx = TaskContext::from_waker(&waker);
        assert!(Pin::new(&mut stream).poll_next(&mut cx).is_pending());
        assert_eq!(stream.transport_bytes(), payload.len() as u64);
        assert!(stream.transport_idle_for() < std::time::Duration::from_secs(1));
    }
}

#[test]
fn responses_empty_chunks_do_not_reset_transport_idle() {
    use futures::StreamExt;
    use futures::task::noop_waker;
    let input = futures::stream::iter([Ok(Bytes::new())]).chain(futures::stream::pending());
    let mut stream = OpenAIResponsesStream::new(input);
    stream.last_transport_activity =
        std::time::Instant::now() - std::time::Duration::from_secs(300);
    let waker = noop_waker();
    let mut cx = TaskContext::from_waker(&waker);
    assert!(Pin::new(&mut stream).poll_next(&mut cx).is_pending());
    assert_eq!(stream.transport_bytes(), 0);
    assert!(stream.transport_idle_for() >= std::time::Duration::from_secs(300));
}

#[test]
fn cache_response_evidence_records_native_diagnosis_without_response_contents() {
    let response = serde_json::json!({
        "id": "resp_private_identifier", "model": "gpt-6.1-sol", "service_tier": "default",
        "usage": {"input_tokens": 30743, "input_tokens_details": {"cached_tokens": 20096}},
        "output": [{"content": "PRIVATE_PROMPT"}],
        "prompt_cache_diagnostics": {
            "type": "cache_miss", "reason": "service_tier_changed",
            "comparison_reusable_tokens": 30379, "cache_missed_tokens": 10283,
            "private_detail": "PRIVATE_PROVIDER_DATA"
        }
    });
    let evidence = cache_response_evidence(&response);
    assert!(evidence["response_id_hash"].as_u64().is_some());
    assert_eq!(evidence["model"], "gpt-6.1-sol");
    assert_eq!(evidence["service_tier"], "default");
    assert_eq!(evidence["input_tokens"], 30743);
    assert_eq!(evidence["cached_tokens"], 20096);
    assert_eq!(evidence["diagnostic_type"], "cache_miss");
    assert_eq!(evidence["diagnostic_reason"], "service_tier_changed");
    assert_eq!(evidence["comparison_reusable_tokens"], 30379);
    assert_eq!(evidence["cache_missed_tokens"], 10283);
    let serialized = evidence.to_string();
    for private in [
        "resp_private_identifier",
        "PRIVATE_PROMPT",
        "PRIVATE_PROVIDER_DATA",
    ] {
        assert!(!serialized.contains(private));
    }
}

#[test]
fn cache_response_evidence_does_not_invent_missing_or_malformed_metadata() {
    let evidence = cache_response_evidence(&serde_json::json!({
        "model": "invalid\nlog entry", "service_tier": "x".repeat(129),
        "usage": {"input_tokens": -1, "input_tokens_details": {"cached_tokens": "20096"}},
        "prompt_cache_diagnostics": {
            "type": "unknown PRIVATE_DATA", "reason": "unknown PRIVATE_DATA",
            "comparison_reusable_tokens": -10, "cache_missed_tokens": "10283"
        }
    }));
    assert!(evidence.as_object().unwrap().values().all(Value::is_null));
    let missing = cache_response_evidence(&serde_json::json!({}));
    assert!(missing.as_object().unwrap().values().all(Value::is_null));
}

#[test]
fn cache_response_evidence_matches_compatibility_usage_counters() {
    let evidence = cache_response_evidence(&serde_json::json!({"usage": {
        "input_tokens_details": {"cached_tokens": null},
        "prompt_tokens_details": {"cached_tokens": 1024, "cache_write_tokens": 128}
    }}));
    assert_eq!(evidence["cached_tokens"], 1024);
    assert_eq!(evidence["cache_write_tokens"], 128);
    let absent = cache_response_evidence(&serde_json::json!({"usage": {"input_tokens": 2048}}));
    assert!(absent["cached_tokens"].is_null());
    assert!(absent["cache_write_tokens"].is_null());
}

#[test]
fn service_tier_metadata_is_provider_reported_and_precedes_completion() {
    for kind in ["response.created", "response.completed"] {
        for tier in ["default", "priority", "ultrafast"] {
            let frame = serde_json::json!({"type":kind,"response":{"service_tier":tier}});
            let mut pending = VecDeque::new();
            let event = parse_openai_response_event(
                &frame.to_string(),
                &mut Default::default(),
                &mut false,
                &mut HashMap::new(),
                &mut HashSet::new(),
                &mut pending,
            );
            assert!(
                matches!(event, Some(StreamEvent::ServiceTier { tier: actual, requested: None }) if actual == tier)
            );
            if kind == "response.completed" {
                assert!(matches!(
                    pending.pop_front(),
                    Some(StreamEvent::MessageEnd { .. })
                ));
            }
            assert!(pending.is_empty());
        }
    }
}

#[test]
fn service_tier_metadata_does_not_infer_missing_or_invalid_tiers() {
    for response in [
        serde_json::json!({}),
        serde_json::json!({"service_tier":null}),
        serde_json::json!({"service_tier":3}),
        serde_json::json!({"service_tier":" "}),
    ] {
        let frame = serde_json::json!({"type":"response.created","response":response});
        assert!(
            parse_openai_response_event(
                &frame.to_string(),
                &mut Default::default(),
                &mut false,
                &mut HashMap::new(),
                &mut HashSet::new(),
                &mut VecDeque::new(),
            )
            .is_none()
        );
    }
}

#[test]
fn usage_preserves_inclusive_input_and_optional_cache_details() {
    for (usage, expected_read, expected_write) in [
        (
            serde_json::json!({"input_tokens_details": {
                "cached_tokens": 12000, "cache_write_tokens": 3000
            }}),
            Some(12000),
            Some(3000),
        ),
        (
            serde_json::json!({"input_tokens_details": {
                "cached_tokens": 0, "cache_write_tokens": 15000
            }}),
            Some(0),
            Some(15000),
        ),
        (
            serde_json::json!({"input_tokens_details": {"cached_tokens": 12000}}),
            Some(12000),
            None,
        ),
        (serde_json::json!({}), None, None),
        (
            serde_json::json!({"input_tokens_details": null}),
            None,
            None,
        ),
        (
            serde_json::json!({"input_tokens_details": {
                "cached_tokens": -1, "cache_write_tokens": "3000"
            }}),
            None,
            None,
        ),
        (
            serde_json::json!({"prompt_tokens_details": {
                "cached_tokens": 12000, "cache_write_tokens": 3000
            }}),
            Some(12000),
            Some(3000),
        ),
        (
            serde_json::json!({
                "input_tokens_details": {"cached_tokens": null},
                "prompt_tokens_details": {
                    "cached_tokens": 12000, "cache_write_tokens": 3000
                }
            }),
            Some(12000),
            Some(3000),
        ),
        (
            serde_json::json!({
                "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0},
                "prompt_tokens_details": {
                    "cached_tokens": 12000, "cache_write_tokens": 3000
                }
            }),
            Some(0),
            Some(0),
        ),
    ] {
        let mut usage = usage;
        usage["input_tokens"] = serde_json::json!(15000);
        usage["output_tokens"] = serde_json::json!(200);
        let response = serde_json::json!({"usage": usage});
        let Some(StreamEvent::TokenUsage {
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        }) = extract_usage_from_response(&response)
        else {
            panic!("missing usage for {response}");
        };
        assert_eq!(input_tokens, Some(15000), "{response}");
        assert_eq!(output_tokens, Some(200), "{response}");
        assert_eq!(cache_read_input_tokens, expected_read, "{response}");
        assert_eq!(cache_creation_input_tokens, expected_write, "{response}");
    }
}

#[test]
fn terminal_responses_emit_cache_write_only_usage_before_message_end() {
    for kind in ["response.completed", "response.incomplete"] {
        let frame = serde_json::json!({
            "type": kind,
            "response": {"usage": {"input_tokens_details": {"cache_write_tokens": 1024}}}
        });
        let mut pending = VecDeque::new();
        let event = parse_openai_response_event(
            &frame.to_string(),
            &mut Default::default(),
            &mut false,
            &mut HashMap::new(),
            &mut HashSet::new(),
            &mut pending,
        );
        assert!(matches!(
            event,
            Some(StreamEvent::TokenUsage {
                input_tokens: None,
                output_tokens: None,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: Some(1024),
            })
        ));
        assert!(matches!(
            pending.pop_front(),
            Some(StreamEvent::MessageEnd { .. })
        ));
        assert!(pending.is_empty());
    }
}

#[test]
fn missing_usage_does_not_report_a_cache_miss() {
    for response in [
        serde_json::json!({}),
        serde_json::json!({"usage": null}),
        serde_json::json!({"usage": {}}),
        serde_json::json!({"usage": {"input_tokens_details": {}}}),
    ] {
        assert!(extract_usage_from_response(&response).is_none());
    }
}

#[test]
fn terminal_details_beat_retry_hints_but_quoted_output_is_not_an_error() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    use serde_json::json;
    let summary = json!({"message":"overloaded", "retry_after": 5});
    let response = json!({"error":summary,"output":[{"text":"hosted turn explicitly cancelled"}]});
    assert_eq!(
        extract_error_with_retry(&json!({"response":response})),
        ("overloaded".into(), Some(5))
    );
    let nested = json!({"message":"Invalid request","details":[{"cause":"tool outcome unknown: missing receipt"}],"retry_after":30});
    for (response, top_level) in [
        (None, Some(nested.clone())),
        (Some(json!({"error":nested})), None),
        (
            Some(json!({"error":summary,"status_message":"hosted turn explicitly cancelled"})),
            Some(nested),
        ),
        (
            Some(json!({"status_message":"tool outcome unknown: missing receipt"})),
            Some(summary),
        ),
    ] {
        let (message, hint) =
            extract_error_with_retry(&json!({"response":response, "error":top_level}));
        assert_eq!(turn_stop(&message), Some(TurnStop::Unknown), "{message}");
        assert_eq!(hint, None);
    }
}

#[test]
fn overload_code_stays_in_the_header_when_repeated_in_prose() {
    let frame = serde_json::json!({"response":{"error":{
        "type":"server_error", "code":"server_is_overloaded", "retry_after":3,
        "message":"Upstream timeout [server_is_overloaded]"
    }}});
    let (message, hint) = extract_error_with_retry(&frame);
    assert_eq!(
        message,
        "server_error (server_is_overloaded): Upstream timeout [server_is_overloaded]"
    );
    assert_eq!(hint, Some(3));

    let conflict = serde_json::json!({"error":{
        "type":"insufficient_quota", "code":"server_is_overloaded", "message":"insufficient_quota"
    }});
    assert_eq!(
        extract_error_with_retry(&conflict).0,
        "insufficient_quota (server_is_overloaded): insufficient_quota"
    );

    for kind in ["", "  ", "error"] {
        let frame = serde_json::json!({"error":{
            "type":kind, "code":"server_is_overloaded", "message":"upstream connection reset"
        }});
        assert_eq!(
            extract_error_with_retry(&frame).0,
            "server_is_overloaded: upstream connection reset"
        );
    }
}

#[test]
fn structured_stream_read_error_is_extracted_and_classified_as_transient() {
    let error = serde_json::json!({
        "type": "upstream_error",
        "code": "stream_read_error"
    });

    let (message, retry_after) = extract_error_with_retry(&serde_json::json!({"error":error}));

    assert_eq!(
        message,
        "upstream_error (stream_read_error): OpenAI response stream error (unknown)"
    );
    assert_eq!(retry_after, None);
    assert!(jcode_provider_core::is_transient_transport_error(&message));
}

#[test]
fn tool_call_examples_stay_literal_in_text_events() {
    for text in [
        "to=functions.read {\"file_path\":\"README.md\"}",
        "The literal marker `to=functions.read` is followed by {}.",
        "```json\nto=functions.read {\"file_path\":\"README.md\"}\n```\nEnd of example.",
        r#""to=functions.read {\"file_path\":\"README.md\"}""#,
    ] {
        let mut pending = VecDeque::new();
        let mut calls = HashMap::new();
        let mut completed = HashSet::new();
        let event = parse_openai_response_event(
            &serde_json::json!({"type":"response.output_text.delta", "delta":text}).to_string(),
            &mut Default::default(),
            &mut false,
            &mut calls,
            &mut completed,
            &mut pending,
        );
        assert!(matches!(event, Some(StreamEvent::TextDelta(actual)) if actual == text));
        assert!(pending.is_empty());
        assert!(calls.is_empty());
        assert!(completed.is_empty());
    }
}

#[test]
fn parse_openai_response_event_ignores_malformed_json_chunks() {
    let mut response_text = Default::default();
    let mut saw_thinking_delta = false;
    let mut streaming_tool_calls = HashMap::new();
    let mut completed_tool_items = HashSet::new();
    let mut pending = VecDeque::new();

    let event = parse_openai_response_event(
        "{not-json}",
        &mut response_text,
        &mut saw_thinking_delta,
        &mut streaming_tool_calls,
        &mut completed_tool_items,
        &mut pending,
    );

    assert!(event.is_none());
    response_text.finish(None, &mut pending);
    assert!(streaming_tool_calls.is_empty());
    assert!(completed_tool_items.is_empty());
    assert!(pending.is_empty());
}

#[test]
fn response_completed_emits_message_end_even_when_payload_mentions_fallback() {
    // Regression: when the model edits source that mentions the websocket
    // fallback phrase, that text rides along inside structured events. A
    // `response.completed` frame containing the phrase must still produce a
    // MessageEnd, otherwise the stream "ends before the completion marker".
    let mut response_text = Default::default();
    let mut saw_thinking_delta = false;
    let mut streaming_tool_calls = HashMap::new();
    let mut completed_tool_items = HashSet::new();
    let mut pending = VecDeque::new();

    let payload = serde_json::json!({
        "type": "response.completed",
        "response": {
            "status": "completed",
            "output": [{
                "type": "message",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": "falling back from websockets to https transport"
                }]
            }]
        }
    })
    .to_string();

    let event = parse_openai_response_event(
        &payload,
        &mut response_text,
        &mut saw_thinking_delta,
        &mut streaming_tool_calls,
        &mut completed_tool_items,
        &mut pending,
    );

    assert!(
        matches!(event, Some(StreamEvent::MessageEnd { .. })),
        "expected MessageEnd, got {event:?}"
    );
}

#[test]
fn function_call_arguments_with_fallback_phrase_still_emit_tool_call() {
    let mut response_text = Default::default();
    let mut saw_thinking_delta = false;
    let mut streaming_tool_calls = HashMap::new();
    let mut completed_tool_items = HashSet::new();
    let mut pending = VecDeque::new();

    let payload = serde_json::json!({
        "type": "response.function_call_arguments.done",
        "item_id": "fc_1",
        "call_id": "call_1",
        "name": "bash",
        "arguments": "{\"command\":\"echo falling back from websockets to https transport\"}"
    })
    .to_string();

    let event = parse_openai_response_event(
        &payload,
        &mut response_text,
        &mut saw_thinking_delta,
        &mut streaming_tool_calls,
        &mut completed_tool_items,
        &mut pending,
    );

    assert!(
        matches!(event, Some(StreamEvent::ToolUseStart { .. })),
        "expected ToolUseStart, got {event:?}"
    );
}

#[test]
fn plain_text_fallback_notice_is_still_dropped() {
    let mut response_text = Default::default();
    let mut saw_thinking_delta = false;
    let mut streaming_tool_calls = HashMap::new();
    let mut completed_tool_items = HashSet::new();
    let mut pending = VecDeque::new();

    let event = parse_openai_response_event(
        "falling back from websockets to https transport",
        &mut response_text,
        &mut saw_thinking_delta,
        &mut streaming_tool_calls,
        &mut completed_tool_items,
        &mut pending,
    );

    assert!(event.is_none());
}

fn collect_events_from_chunks(chunks: &[&str]) -> Vec<StreamEvent> {
    use futures::StreamExt;
    let input = futures::stream::iter(
        chunks
            .iter()
            .map(|chunk| Ok::<Bytes, reqwest::Error>(Bytes::from(chunk.to_string())))
            .collect::<Vec<_>>(),
    );
    futures::executor::block_on(OpenAIResponsesStream::new(input).collect::<Vec<_>>())
        .into_iter()
        .map(|event| event.expect("stream event"))
        .collect()
}

#[test]
fn crlf_event_delimiters_deliver_text_and_completion() {
    let text = "hi";
    let delta = serde_json::json!({
        "type": "response.output_text.delta",
        "delta": text,
    });
    let completed = serde_json::json!({
        "type": "response.completed",
        "response": {"status": "completed"},
    });
    let body = format!("data: {delta}\r\n\r\ndata: {completed}\r\n\r\n");

    let events = collect_events_from_chunks(&[body.as_str()]);

    assert!(
        events
            .iter()
            .any(|event| matches!(event, StreamEvent::TextDelta(value) if value == text)),
        "expected the text delta from CRLF events, got {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, StreamEvent::MessageEnd { .. })),
        "expected the completion marker from CRLF events, got {events:?}"
    );
}

#[test]
fn crlf_event_delimiters_survive_chunk_boundaries() {
    let delta = serde_json::json!({"type": "response.output_text.delta", "delta": "hi"});
    let completed =
        serde_json::json!({"type": "response.completed", "response": {"status": "completed"}});
    let body = format!("data: {delta}\r\n\r\ndata: {completed}\r\n\r\n");
    // Split inside the CRLF pair that separates the events.
    let split = body.find("\r\n\r\n").expect("CRLF delimiter") + 3;
    let (head, tail) = body.split_at(split);

    let events = collect_events_from_chunks(&[head, tail]);

    assert!(
        events
            .iter()
            .any(|event| matches!(event, StreamEvent::TextDelta(value) if value == "hi")),
        "got {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, StreamEvent::MessageEnd { .. })),
        "got {events:?}"
    );
}

#[test]
fn stream_end_flushes_a_trailing_event_without_a_blank_line() {
    let completed =
        serde_json::json!({"type": "response.completed", "response": {"status": "completed"}});
    for body in [
        format!("data: {completed}"),
        format!("data: {completed}\r\n"),
        format!("data: {completed}\n"),
        // The trailing event may follow ordinary delimited events.
        format!("data: {{\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}}\n\ndata: {completed}"),
        "data: [DONE]".to_string(),
    ] {
        let events = collect_events_from_chunks(&[body.as_str()]);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, StreamEvent::MessageEnd { .. })),
            "expected the trailing event to be delivered for {body:?}, got {events:?}"
        );
    }
}

#[test]
fn stream_end_does_not_complete_a_truncated_trailing_event() {
    let truncated =
        r#"data: {"type":"response.completed","response":{"status":"compl"#.to_string();
    let events = collect_events_from_chunks(&[truncated.as_str()]);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, StreamEvent::MessageEnd { .. })),
        "a cut-off JSON object must not produce a completion marker: {events:?}"
    );
}
