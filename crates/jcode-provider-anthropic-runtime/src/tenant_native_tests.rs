//! Native Messages wire regressions for credential snapshots owned by tenants.
use super::*;
use futures::StreamExt;
use serde_json::Value;
use std::io::{Read, Write};
use std::time::Duration;

fn mock<const N: usize>(
    responses: [(&'static str, &'static str); N],
) -> (String, std::thread::JoinHandle<[(String, Value); N]>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/messages", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        responses.map(|(status, response)| serve(&listener, status, response))
    });
    (endpoint, server)
}

fn serve(listener: &std::net::TcpListener, status: &str, response: &str) -> (String, Value) {
    let (mut socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut bytes = Vec::new();
    let (headers, body) = loop {
        let mut chunk = [0; 8192];
        let n = socket.read(&mut chunk).unwrap();
        assert!(n > 0);
        bytes.extend_from_slice(&chunk[..n]);
        if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]).to_string();
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            if bytes.len() >= end + 4 + length {
                break (
                    headers,
                    serde_json::from_slice(&bytes[end + 4..end + 4 + length]).unwrap(),
                );
            }
        }
    };
    let length = response.len();
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\n\
         Content-Length: {length}\r\nConnection: close\r\n\r\n{response}"
    )
    .unwrap();
    (headers.to_ascii_lowercase(), body)
}

fn requests_sent(events: &[Result<StreamEvent>]) -> usize {
    events
        .iter()
        .filter(|event| {
            matches!(
                event,
                Ok(StreamEvent::ConnectionPhase {
                    phase: jcode_message_types::ConnectionPhase::SendingRequest
                })
            )
        })
        .count()
}

fn spec(
    token: &str,
    oauth: bool,
    endpoint: Option<String>,
) -> jcode_base::provider::external::TenantNativeProviderSpec {
    jcode_base::provider::external::TenantNativeProviderSpec {
        model: "claude-future-tenant-model".into(),
        allow_model_fallback: false,
        fallbacks: Default::default(),
        access_token: token.into(),
        oauth,
        account_id: oauth.then(|| format!("account-{token}")),
        endpoint,
    }
}

const RESPONSE: &str = concat!(
    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-tenant\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-future-tenant-model\",\"usage\":{\"input_tokens\":3,\"output_tokens\":0}}}\n\n",
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"tenant reply\"}}\n\n",
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
);

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn tenant_native_messages_isolate_credentials_and_preserve_images_tools() {
    let _lock = jcode_base::storage::lock_test_env();
    let env_before: Vec<_> = std::env::vars_os().collect();
    let (a_endpoint, a_server) = mock([("200 OK", RESPONSE)]);
    let (b_endpoint, b_server) = mock([("200 OK", RESPONSE)]);
    let a = AnthropicProvider::new_tenant(spec("tenant-a", true, Some(a_endpoint))).unwrap();
    let b = AnthropicProvider::new_tenant(spec("tenant-b", false, Some(b_endpoint))).unwrap();
    let messages = [
        Message::user_with_images("describe", vec![("image/png".into(), "aW1hZ2U=".into())]),
        serde_json::from_value(serde_json::json!({"role":"assistant","content":[{"type":"tool_use","id":"call_history","name":"tenant_tool","input":{"query":"prior"}}]})).unwrap(),
        Message::tool_result("call_history", "tenant-history-result", false),
    ];
    let tools = [ToolDefinition::new(
        "tenant_tool",
        "test",
        serde_json::json!({"type":"object","properties":{}}),
    )];
    futures::future::join_all([&a, &b].into_iter().map(|provider| async {
        let mut stream = provider
            .complete(&messages, &tools, "tenant system", None)
            .await
            .unwrap();
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            if let StreamEvent::TextDelta(delta) = event.unwrap() {
                text.push_str(&delta);
            }
        }
        assert_eq!(text, "tenant reply");
        assert_eq!(provider.model(), "claude-future-tenant-model");
    }))
    .await;
    let [(a_headers, a_body)] = a_server.join().unwrap();
    let [(b_headers, b_body)] = b_server.join().unwrap();
    assert!(a_headers.contains("authorization: bearer tenant-a"));
    assert!(!a_headers.contains("tenant-b"));
    assert!(b_headers.contains("x-api-key: tenant-b"));
    assert!(!b_headers.contains("authorization:"));
    for body in [a_body, b_body] {
        assert_eq!(body["model"], "claude-future-tenant-model");
        assert!(body["tools"].to_string().contains("tenant_tool"));
        assert!(body["messages"].to_string().contains("aW1hZ2U="));
        assert!(body["messages"].to_string().contains("image/png"));
        assert!(
            body["messages"]
                .to_string()
                .contains("tenant-history-result")
        );
        assert!(body["messages"].to_string().contains("call_history"));
    }
    assert_eq!(env_before, std::env::vars_os().collect::<Vec<_>>());
}

#[tokio::test]
async fn tenant_native_messages_rejection_never_refreshes_host_credentials() {
    let (endpoint, server) = mock([(
        "401 Unauthorized",
        r#"{"type":"error","error":{"type":"authentication_error","message":"token expired"}}"#,
    )]);
    let provider =
        AnthropicProvider::new_tenant(spec("expired-tenant", true, Some(endpoint))).unwrap();
    let mut stream = provider
        .complete(&[Message::user("hello")], &[], "", None)
        .await
        .unwrap();
    let errors = tokio::time::timeout(Duration::from_secs(5), async {
        let mut errors = Vec::new();
        while let Some(event) = stream.next().await {
            if let Err(error) = event {
                errors.push(format!("{error:#}"));
            }
        }
        errors
    })
    .await
    .expect("rejected snapshot must not perform a host OAuth refresh");
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("401"), "{errors:?}");
    let [(headers, _)] = server.join().unwrap();
    assert!(headers.contains("authorization: bearer expired-tenant"));
}

#[tokio::test]
async fn tenant_native_messages_fork_keeps_credential_and_future_model() {
    let (endpoint, server) = mock([("200 OK", RESPONSE)]);
    let provider =
        AnthropicProvider::new_tenant(spec("fork-tenant", true, Some(endpoint))).unwrap();
    let fork = provider.fork();
    drop(provider);
    let mut stream = fork
        .complete(&[Message::user("hello")], &[], "", None)
        .await
        .unwrap();
    while let Some(event) = stream.next().await {
        event.unwrap();
    }
    assert_eq!(fork.model(), "claude-future-tenant-model");
    let [(headers, body)] = server.join().unwrap();
    assert!(headers.contains("authorization: bearer fork-tenant"));
    assert_eq!(body["model"], "claude-future-tenant-model");
}

#[test]
fn tenant_native_messages_reject_invalid_snapshots() {
    assert!(AnthropicProvider::new_tenant(spec("", false, None)).is_err());
    let mut empty_model = spec("key", false, None);
    empty_model.model.clear();
    assert!(AnthropicProvider::new_tenant(empty_model).is_err());
    assert!(
        AnthropicProvider::new_tenant(spec("key", false, Some("file:///etc/passwd".into())))
            .is_err()
    );
}

const EFFORT_REJECTED: &str = r#"{"error":{"type":"invalid_request_error","message":"This model does not support the effort parameter. tenant-secret"}}"#;
const MODEL_REJECTED: &str = r#"{"error":{"type":"not_found_error","message":"Claude Fable 5 is not available. Please use Opus 4.8."}}"#;
const FABLE_LIMIT: &str =
    r#"{"error":{"type":"rate_limit_error","message":"Fable weekly usage limit reached"}}"#;
const DONE: &str = concat!(
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
);

#[tokio::test]
async fn opus_56_follow_up_allows_mismatched_thinking_without_dropping_history() {
    // Older sessions put the answer before the block that was signed before it.
    // Anthropic must decide which blocks are still valid, not the local client.
    let mut previous = Message::assistant_text("previous answer");
    previous.content.push(ContentBlock::AnthropicThinking {
        thinking: "summary".into(),
        signature: "bound-signature".into(),
    });
    let messages = [Message::user("first"), previous, Message::user("next")];
    for oauth in [true, false] {
        let (endpoint, server) = mock([("200 OK", DONE)]);
        let mut injected = spec("tenant-secret", oauth, Some(endpoint));
        injected.model = "claude-opus-5-6".into();
        let provider = AnthropicProvider::new_tenant(injected).unwrap();
        let events: Vec<_> = provider
            .complete_split(&messages, &[], "static", "dynamic", None)
            .await
            .unwrap()
            .collect()
            .await;
        assert!(events.iter().all(Result::is_ok), "{events:?}");
        assert_eq!(requests_sent(&events), 1);
        let [(headers, body)] = server.join().unwrap();
        assert!(headers.contains(if oauth {
            "authorization: bearer tenant-secret"
        } else {
            "x-api-key: tenant-secret"
        }));
        assert_eq!(body["model"], "claude-opus-5-6");
        assert_eq!(body["messages"][1]["content"][0]["text"], "previous answer");
        assert_eq!(
            body["messages"][1]["content"][1]["signature"],
            "bound-signature"
        );
        assert_eq!(
            body["thinking"]["block_binding"]["prefix_mismatch_behavior"],
            "drop_block"
        );
        let betas = headers
            .lines()
            .find_map(|l| l.strip_prefix("anthropic-beta: "))
            .unwrap();
        assert_eq!(
            betas
                .split(',')
                .filter(|b| b.trim() == "thinking-binding-controls-2026-08-01")
                .count(),
            1
        );
        assert_eq!(betas.contains("oauth-2025-04-20"), oauth);
    }
}

const SIGNATURE_REJECTED: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.1: Invalid `signature` in `thinking` block"}}"#;

#[tokio::test]
async fn rejected_thinking_is_resent_once_without_it_then_left_out_of_later_turns() {
    // Up to v1.11.8 a turn's signatures were joined and saved after its text.
    // `drop_block` does not cover a signature that cannot be verified.
    let signed = |text: &str, signature: &str| {
        let mut message = Message::assistant_text(text);
        message.content.push(ContentBlock::AnthropicThinking {
            thinking: "summary".into(),
            signature: signature.into(),
        });
        message
    };
    for tenant in [true, false] {
        let (endpoint, server) = mock([
            ("400 Bad Request", SIGNATURE_REJECTED),
            ("200 OK", DONE),
            ("200 OK", DONE),
        ]);
        let mut injected = spec("tenant-secret", false, Some(endpoint));
        injected.model = "claude-opus-5-6".into();
        let mut provider = AnthropicProvider::new_tenant(injected).unwrap();
        // The local retry loop and the tenant repair are separate paths.
        provider.direct_transport.tenant = tenant;
        let mut messages = vec![
            Message::user("first"),
            signed("saved answer", "sig1sig2"),
            Message::user("next"),
        ];
        // A fork of the session shares the transcript, so it must not relearn.
        for (provider, sent) in [(&provider as &dyn Provider, 2), (&*provider.fork(), 1)] {
            let events: Vec<_> = provider
                .complete(&messages, &[], "", None)
                .await
                .unwrap()
                .collect()
                .await;
            assert!(events.iter().all(Result::is_ok), "{events:?}");
            assert_eq!(requests_sent(&events), sent);
            messages.extend([signed("new answer", "sig3"), Message::user("more")]);
        }
        let [(_, first), (_, retry), (_, follow_up)] = server.join().unwrap();
        let signatures = |body: &Value| -> Vec<String> {
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|message| message["content"].as_array().unwrap())
                .filter_map(|block| Some(block.get("signature")?.as_str()?.to_owned()))
                .collect()
        };
        assert_eq!(signatures(&first), ["sig1sig2"]);
        assert!(signatures(&retry).is_empty());
        assert_eq!(signatures(&follow_up), ["sig3"]);
        for body in [&retry, &follow_up] {
            assert_eq!(body["messages"][1]["content"][0]["text"], "saved answer");
            assert_eq!(body["thinking"], first["thinking"]);
        }
    }
}

#[tokio::test]
async fn thinking_rejection_without_replayed_thinking_is_reported_unchanged() {
    let (endpoint, server) = mock([("400 Bad Request", SIGNATURE_REJECTED)]);
    let provider =
        AnthropicProvider::new_tenant(spec("tenant-secret", false, Some(endpoint))).unwrap();
    let events: Vec<_> = provider
        .complete(&[Message::user("no thinking to remove")], &[], "", None)
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(requests_sent(&events), 1);
    assert!(events.iter().any(Result::is_err));
    server.join().unwrap();
}

#[tokio::test]
async fn tenant_pinned_model_repairs_reasoning_and_search_history_before_acceptance() {
    let (endpoint, server) = mock([
        ("400 Bad Request", EFFORT_REJECTED),
        (
            "400 Bad Request",
            "Invalid `encrypted_content` in `search_result` block",
        ),
        ("200 OK", DONE),
    ]);
    let mut injected = spec("tenant-secret", true, Some(endpoint));
    injected.model = "claude-opus-5-5".into();
    let provider = AnthropicProvider::new_tenant(injected).unwrap();
    provider.set_reasoning_effort("swarm").unwrap();
    let native = |item| ContentBlock::ProviderNative {
        provider: jcode_message_types::provider_native::PROVIDER_NATIVE_ANTHROPIC.into(),
        item,
    };
    let mut history = Message::assistant_text("");
    history.content = vec![
        native(json!({
            "type":"server_tool_use", "id":"srvtoolu_1", "name":"web_search",
            "input":{"query":"desks"}
        })),
        native(json!({
            "type":"web_search_tool_result", "tool_use_id":"srvtoolu_1",
            "content":[{
                "type":"web_search_result", "url":"https://a.example",
                "title":"A", "encrypted_content":"bad"
            }]
        })),
    ]
    .into();
    let tool = ToolDefinition::new(
        "websearch",
        jcode_message_types::provider_native::LOCAL_WEBSEARCH_DESCRIPTION,
        json!({"type":"object","properties":{}}),
    );
    let events: Vec<_> = provider
        .complete(
            &[Message::user("search"), history, Message::user("more")],
            &[tool],
            "",
            None,
        )
        .await
        .unwrap()
        .collect()
        .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "done"))
    );
    assert!(!format!("{events:?}").contains("tenant-secret"));
    let wires = server.join().unwrap();
    for (headers, request) in &wires {
        assert!(headers.contains("authorization: bearer tenant-secret"));
        assert_eq!(request["model"], "claude-opus-5-5");
        assert_eq!(
            request["thinking"]["block_binding"]["prefix_mismatch_behavior"],
            "drop_block"
        );
        assert!(request.get("temperature").is_none());
    }
    let [(_, first), (_, repaired), (_, final_request)] = wires;
    assert_eq!(first["output_config"]["effort"], "max");
    assert!(repaired.get("output_config").is_none());
    assert!(
        repaired["messages"]
            .to_string()
            .contains("encrypted_content")
    );
    let history = final_request["messages"].to_string();
    assert!(!history.contains("encrypted_content"));
    assert!(history.contains("desks") && history.contains("https://a.example"));
    assert_eq!(provider.reasoning_effort().as_deref(), Some("swarm"));
    assert!(provider.credentials.read().await.is_none());
}

#[tokio::test]
async fn tenant_implicit_model_replacement_reshapes_split_request_on_same_credential() {
    for (oauth, status, body, expected) in [
        (false, "404 Not Found", MODEL_REJECTED, "claude-opus-4-8"),
        (true, "429 Too Many Requests", FABLE_LIMIT, DEFAULT_MODEL),
    ] {
        let (endpoint, server) = mock([(status, body), ("200 OK", DONE)]);
        let mut injected = spec("tenant-secret", oauth, Some(endpoint));
        injected.model = "claude-fable-5".into();
        injected.allow_model_fallback = true;
        let provider = AnthropicProvider::new_tenant(injected).unwrap();
        let fork = provider.fork();
        fork.set_model("claude-sonnet-4-6").unwrap();
        let events: Vec<_> = provider
            .complete_split(&[Message::user("hello")], &[], "static", "dynamic", None)
            .await
            .unwrap()
            .collect()
            .await;
        assert!(events.iter().all(Result::is_ok), "{events:?}");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "done"))
        );
        assert!(events.iter().any(|event| matches!(event, Ok(StreamEvent::StatusDetail { detail }) if detail.contains(expected))));
        let [(initial_headers, initial), (headers, replacement)] = server.join().unwrap();
        let credential = if oauth {
            "authorization: bearer tenant-secret"
        } else {
            "x-api-key: tenant-secret"
        };
        assert!(initial_headers.contains(credential) && headers.contains(credential));
        assert_eq!(initial["model"], "claude-fable-5");
        assert_eq!(replacement["model"], expected);
        assert_eq!(replacement["messages"], initial["messages"]);
        assert_eq!(replacement["system"], initial["system"]);
        assert_eq!(
            replacement["output_config"]["effort"],
            AnthropicProvider::default_reasoning_effort_for_model(expected).unwrap()
        );
        assert_eq!(provider.model(), expected);
        assert_eq!(fork.model(), "claude-sonnet-4-6");
    }
}

#[tokio::test]
async fn tenant_no_replay_for_model_pins_auth_general_quota_or_accepted_streams() {
    let partial = concat!(
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n",
        "event: error\ndata: {\"type\":\"server_error\",\"message\":\"400 Bad Request: thinking not supported\"}\n\n"
    );
    for (oauth, allow, pin, status, body) in [
        (true, false, false, "404 Not Found", MODEL_REJECTED),
        (true, true, true, "404 Not Found", MODEL_REJECTED),
        (
            true,
            true,
            false,
            "404 Not Found",
            "Endpoint is not available",
        ),
        (true, false, false, "429 Too Many Requests", FABLE_LIMIT),
        (false, true, false, "429 Too Many Requests", FABLE_LIMIT),
        (
            true,
            true,
            false,
            "429 Too Many Requests",
            "Fable burst rate limit",
        ),
        (
            true,
            true,
            false,
            "429 Too Many Requests",
            "weekly rate limit",
        ),
        (true, true, false, "401 Unauthorized", EFFORT_REJECTED),
        (
            true,
            true,
            false,
            "400 Bad Request",
            "tool outcome unknown: thinking is not supported",
        ),
        (
            true,
            true,
            false,
            "429 Too Many Requests",
            "hosted turn explicitly cancelled: Fable weekly rate limit",
        ),
        (true, true, false, "503 Service Unavailable", MODEL_REJECTED),
        (true, true, false, "200 OK", partial),
    ] {
        let (endpoint, server) = mock([(status, body)]);
        let mut injected = spec("tenant-secret", oauth, Some(endpoint));
        injected.model = "claude-fable-5".into();
        injected.allow_model_fallback = allow;
        let provider = AnthropicProvider::new_tenant(injected).unwrap();
        if pin {
            provider.set_model("claude-fable-5").unwrap();
        }
        let events: Vec<_> = provider
            .complete(&[Message::user("hello")], &[], "", None)
            .await
            .unwrap()
            .collect()
            .await;
        assert!(events.iter().any(Result::is_err), "{events:?}");
        assert_eq!(requests_sent(&events), 1, "{events:?}");
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Ok(StreamEvent::RetryRollback { .. })))
        );
        if status == "200 OK" {
            assert!(events.iter().any(
                |event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "partial")
            ));
        }
        assert_eq!(provider.model(), "claude-fable-5");
        assert_eq!(server.join().unwrap()[0].1["model"], provider.model());
    }
}

#[tokio::test]
async fn terminal_stream_failure_does_not_commit_the_fallback_model() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    let failure = concat!(
        "event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"overloaded\",\"details\":[{\"cause\":\"tool outcome unknown\\u003a missing receipt\"}]}}\n\n",
        "event: message_stop\ndata: {}\n\n"
    );
    let (endpoint, server) = mock([("404 Not Found", MODEL_REJECTED), ("200 OK", failure)]);
    let mut injected = spec("tenant-secret", false, Some(endpoint));
    injected.model = "claude-fable-5".into();
    injected.allow_model_fallback = true;
    let provider = AnthropicProvider::new_tenant(injected).unwrap();
    let events: Vec<_> = tokio::time::timeout(Duration::from_secs(5), async {
        provider
            .complete(&[Message::user("hello")], &[], "", None)
            .await
            .unwrap()
            .collect()
            .await
    })
    .await
    .expect("terminal SSE failure stalled");
    assert_eq!(requests_sent(&events), 2, "{events:?}");
    assert!(
        matches!(events.last(), Some(Ok(StreamEvent::Error { message, retry_after_secs: None })) if turn_stop(message) == Some(TurnStop::Unknown)),
        "{events:?}"
    );
    assert_eq!(provider.model(), "claude-fable-5");
    assert_eq!(server.join().unwrap()[1].1["model"], "claude-opus-4-8");
}

#[tokio::test]
async fn tenant_unchanged_validation_failure_stops_after_one_correction() {
    for (status, body) in [
        ("400 Bad Request", EFFORT_REJECTED),
        ("404 Not Found", MODEL_REJECTED),
    ] {
        let (endpoint, server) = mock([(status, body); 2]);
        let mut injected = spec("tenant-secret", true, Some(endpoint));
        injected.model = "claude-fable-5".into();
        injected.allow_model_fallback = true;
        let provider = AnthropicProvider::new_tenant(injected).unwrap();
        let events: Vec<_> = provider
            .complete(&[Message::user("hello")], &[], "", None)
            .await
            .unwrap()
            .collect()
            .await;
        assert_eq!(requests_sent(&events), 2, "{events:?}");
        assert!(events.iter().any(Result::is_err));
        let [(_, first), (_, retry)] = server.join().unwrap();
        if status == "400 Bad Request" {
            assert!(first.get("thinking").is_some());
            assert!(retry.get("thinking").is_none() && retry.get("output_config").is_none());
            assert_eq!(retry["temperature"], 1.0);
            assert_eq!(retry["model"], first["model"]);
        } else {
            assert_ne!(retry["model"], first["model"]);
        }
        assert_eq!(provider.model(), "claude-fable-5");
    }
}
