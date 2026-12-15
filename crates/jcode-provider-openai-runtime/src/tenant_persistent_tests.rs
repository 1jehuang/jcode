use super::*;
use jcode_message_types::{ContentBlock, Role, provider_native::PROVIDER_NATIVE_OPENAI};

fn astra(oauth: bool) -> TenantOpenAIProvider {
    let mut route = spec(oauth);
    route.model = "gpt-6.3-astra".into();
    let provider = TenantOpenAIProvider::new(route).unwrap();
    provider.set_reasoning_effort("persistent").unwrap();
    provider
}

fn update() -> Value {
    json!({"type":"configuration_update", "reasoning":{"experimental":{"persistent":{"deadline":"24h"}}},
        "tools":{"add":[{"definition":{"type":"clock"}}]}})
}

fn native(item: Value) -> ContentBlock {
    ContentBlock::ProviderNative {
        provider: PROVIDER_NATIVE_OPENAI.into(),
        item,
    }
}

fn assistant(content: Vec<ContentBlock>) -> ChatMessage {
    ChatMessage {
        role: Role::Assistant,
        content: content.into(),
        timestamp: None,
        tool_duration_ms: None,
    }
}

#[test]
fn persistent_activates_once_after_existing_output_not_on_fresh_requests() {
    let api = astra(false);
    let mut history = vec![ChatMessage::user("first")];
    let fresh = api.request(&history, &[], "instructions");
    assert_eq!(fresh["reasoning"], update()["reasoning"]);
    assert_eq!(fresh["input"].as_array().unwrap().len(), 2);
    history.push(ChatMessage::assistant_text("old answer"));
    history.push(ChatMessage::user("continue"));
    let switched = api.request(&history, &[], "instructions");
    let input = switched["input"].as_array().unwrap();
    assert_eq!(input.last(), Some(&update()));
    assert_eq!(input.len(), 5);
    assert_eq!(input[3]["role"], "user");
    assert!(switched.get("reasoning").is_none());
    assert_eq!(switched["tools"], json!([]));
    assert!(matches!(
        OpenAITransportMode::Auto.for_request(&switched),
        OpenAITransportMode::HTTPS
    ));
    assert_eq!(switched["store"], false);
    assert_eq!(api.request(&history, &[], "instructions"), switched);
}

#[test]
fn persistent_compaction_starts_a_new_window_and_replays_its_native_deadline() {
    let api = astra(false);
    let compact = ChatMessage {
        role: Role::User,
        content: vec![ContentBlock::OpenAICompaction {
            encrypted_content: "opaque".into(),
        }]
        .into(),
        timestamp: None,
        tool_duration_ms: None,
    };
    let mut history = vec![
        ChatMessage::assistant_text("old"),
        compact,
        ChatMessage::user("resume"),
    ];
    let tools = [ToolDefinition::new(
        "clock",
        "UTC",
        json!({"type":"object"}),
    )];
    let first = api.request(&history, &tools, "");
    assert_eq!(first["reasoning"], update()["reasoning"]);
    assert_eq!(first["tools"], json!([{"type":"clock"}]));
    assert_eq!(first["input"], json!(build_responses_input(&history)));
    let deadline = json!({"type":"reasoning_deadline","id":"rd_1","deadline":"2026-12-16T01:00:00Z","reason":"activated"});
    history.push(assistant(vec![native(deadline.clone())]));
    history.push(ChatMessage::assistant_text("done"));
    history.push(ChatMessage::user("next"));
    let next = api.request(&history, &tools, "");
    assert_eq!(next["reasoning"], first["reasoning"]);
    assert_eq!(next["tools"], first["tools"]);
    assert_eq!(next["input"][3], deadline);
    assert!(!next["input"].as_array().unwrap().contains(&update()));

    // Without a recorded activation, the visible answer blocks initial
    // Persistent and the compaction blocks a tool update.
    history.remove(3);
    let resumed = api.request(&history, &tools, "");
    assert_eq!(resumed["reasoning"]["effort"], "max");
    assert!(!persistent_reasoning::enabled(&resumed));
    assert_eq!(resumed["tools"], json!(build_tools(&tools)));
    assert!(resumed["input"].to_string().contains("<persistent_mode>"));
    assert_eq!(api.reasoning_effort().as_deref(), Some("persistent"));
}

#[test]
fn persistent_tool_replay_keeps_deadline_and_clock_without_renewal() {
    let api = astra(false);
    let timing = [
        json!({"type":"reasoning_deadline","id":"rd_1","deadline":"2026-12-08T14:00:00Z","reason":"activated"}),
        json!({"type":"current_time_reminder","id":"ctr_1","current_time":"2026-12-07T14:00:00Z"}),
        json!({"type":"clock_call","id":"cc_1","call_id":"clock1"}),
        json!({"type":"clock_call_output","id":"cco_1","call_id":"clock1","output":"2026-12-07T14:20:00Z"}),
    ];
    let mut blocks: Vec<_> = timing.iter().cloned().map(native).collect();
    blocks.push(ContentBlock::ToolUse {
        id: "call_1".into(),
        name: "lookup".into(),
        input: json!({}),
        thought_signature: None,
    });
    let history = [
        ChatMessage::user("start"),
        assistant(blocks),
        ChatMessage::tool_result("call_1", "done", false),
    ];
    let request = api.request(&history, &[], "");
    let items = request["input"].as_array().unwrap();
    assert_eq!(items.len(), 7);
    assert_eq!(&items[1..5], &timing);
    assert_eq!(items[5]["type"], "function_call");
    assert_eq!(items[6]["type"], "function_call_output");
    assert_eq!(items[6]["output"], "done");
    assert!(!items.contains(&update()));
    api.set_reasoning_effort("max").unwrap();
    for other in [api, astra(true)] {
        let request = other.request(&history, &[], "");
        let items = request["input"].as_array().unwrap();
        assert!(!items.iter().any(|i| timing.contains(i) || i == &update()));
        assert!(request["reasoning"].get("experimental").is_none());
    }
}

#[tokio::test]
async fn persistent_switch_survives_sse_snapshot_and_followup() {
    let output = [
        json!({"type":"reasoning_deadline","id":"rd_1","deadline":"2026-12-08T14:00:00Z","reason":"activated"}),
        json!({"type":"current_time_reminder","id":"ctr_1","current_time":"2026-12-07T14:00:00Z"}),
        json!({"type":"reasoning","id":"rs_1","encrypted_content":"first","summary":[]}),
        json!({"type":"clock_call","id":"cc_1","call_id":"clock1"}),
        json!({"type":"clock_call_output","id":"cco_1","call_id":"clock1","output":"2026-12-07T14:20:00Z"}),
        json!({"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"Checking"}]}),
        json!({"type":"reasoning","id":"rs_2","encrypted_content":"second","summary":[]}),
        json!({"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"Done"}]}),
    ];
    let mut body = String::new();
    for (i, item) in output.iter().enumerate() {
        for kind in ["response.output_item.added", "response.output_item.done"] {
            let event = json!({"type":kind, "output_index":i, "item":item});
            body.push_str(&format!("data: {event}\n\n"));
        }
    }
    let end =
        json!({"type":"response.completed","response":{"status":"completed","output":output}});
    body.push_str(&format!("data: {end}\n\n"));
    let (endpoint, server) = mock(200, body).await;
    let mut api = astra(false);
    api.endpoint = endpoint;
    let mut history = vec![
        ChatMessage::user("start"),
        ChatMessage::assistant_text("old"),
        ChatMessage::user("resume"),
    ];
    let mut stream = api.complete(&history, &[], "", None).await.unwrap();
    let mut saved = jcode_message_types::provider_native::ProviderNativeItems::default();
    let mut text = String::new();
    let mut finished = false;
    while let Some(event) = stream.next().await {
        let event = event.unwrap();
        assert!(!jcode_provider_core::attempt_tracker::stream_event_commits_work(&event));
        match event {
            StreamEvent::ProviderNative { provider, item } => {
                saved.push(text.len(), provider, item)
            }
            StreamEvent::OpenAIReasoning {
                id,
                summary,
                encrypted_content,
                status,
            } => saved.push_openai_reasoning(text.len(), id, summary, encrypted_content, status),
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::MessageEnd { .. } => finished = true,
            StreamEvent::ToolUseStart { .. } | StreamEvent::Error { .. } => {
                panic!("unexpected tool or error")
            }
            _ => {}
        }
    }
    assert!(finished);
    let (_, first) = server.await.unwrap();
    let mut expected = first["input"].as_array().unwrap().clone();
    assert_eq!(expected.last(), Some(&update()));
    expected.extend(output);
    let snapshot = serde_json::to_vec(&assistant(saved.interleave(&text))).unwrap();
    history.push(serde_json::from_slice(&snapshot).unwrap());
    history.push(ChatMessage::user("next"));
    let replay = api.request(&history, &[], "");
    let items = replay["input"].as_array().unwrap();
    assert_eq!(&items[..items.len() - 1], &expected);
    assert_eq!(items.last().unwrap()["role"], "user");
    assert!(replay.get("reasoning").is_none());
    assert_eq!(replay["tools"], first["tools"]);
    assert!(persistent_reasoning::enabled(&replay));
    let fallback = persistent_reasoning::without_clock(&replay);
    assert!(!persistent_reasoning::enabled(&fallback));
    assert_eq!(fallback["reasoning"]["effort"], "max");
    assert!(
        !fallback["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(jcode_message_types::provider_native::is_openai_timing_item)
    );
}

#[test]
fn persistent_failover_after_tool_output_does_not_change_the_call() {
    let history = [
        ChatMessage::user("check"),
        assistant(vec![ContentBlock::ToolUse {
            id: "call_1".into(),
            name: "lookup".into(),
            input: json!({"a":1}),
            thought_signature: None,
        }]),
        ChatMessage::tool_result("call_1", "already ran", false),
    ];
    let request = astra(false).request(&history, &[], "");
    let mut expected = build_responses_input(&history);
    expected.push(update());
    assert_eq!(request["input"], json!(expected));
    let fallback = persistent_reasoning::without_clock(&request);
    assert_eq!(fallback["input"], json!(build_responses_input(&history)));
}

#[tokio::test]
async fn persistent_rejected_clock_retries_once_without_native_history() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut api = astra(false);
    api.endpoint = format!("http://{}/responses", listener.local_addr().unwrap());
    let history = [
        ChatMessage::user("first"),
        ChatMessage::assistant_text("before switch"),
        ChatMessage::user("start persistent"),
        assistant(vec![
            native(json!({"type":"reasoning_deadline","deadline":"2026-12-08T14:00:00Z"})),
            ContentBlock::Text {
                text: "after switch".into(),
                cache_control: None,
            },
            native(json!({"type":"message_phase","phase":"final_answer"})),
        ]),
        ChatMessage::user("resume"),
    ];
    let server = tokio::spawn(async move {
        let rejection = r#"{"error":{"message":"Unsupported tool type: clock"}}"#;
        let (_, first) = serve(&listener, 400, rejection, 0).await;
        let (_, second) = serve(&listener, 400, rejection, 0).await;
        (first, second)
    });
    let events: Vec<_> = api
        .complete(&history, &[], "", None)
        .await
        .unwrap()
        .collect()
        .await;
    assert!(events.iter().any(Result::is_err));
    let (first, second) = server.await.unwrap();
    assert_eq!(first, api.request(&history, &[], ""));
    assert_eq!(first["input"][3], update());
    assert_eq!(second["input"], json!(build_responses_input(&history)));
    assert_eq!(second["reasoning"]["effort"], "max");
    assert_eq!(api.reasoning_effort().as_deref(), Some("persistent"));
}
