//! Wire-level retry, post-output and redaction boundaries for tenant inference.
use super::*;

#[tokio::test]
async fn tenant_https_eof_requires_a_nonrotating_account_identity() -> Result<()> {
    use futures::StreamExt;
    use jcode_provider_core::transport::TenantOpenAIHttpsEof;

    for (model, automatic, fixed) in [
        ("openai-oauth@a:gpt-future-native-2077", false, true),
        ("openai-api-key:gpt-future-native-2077", false, true),
        ("openai-oauth:gpt-future-native-2077", false, false),
        ("gpt-future-native-2077", false, false),
        ("openai-oauth@a:gpt-future-native-2077", true, false),
    ] {
        let mut snapshot: serde_json::Value = serde_json::from_str(&openai_routing_response())?;
        if model.starts_with("openai-api-key:") {
            snapshot["routing"]["routes"][0]["account_key"] = "openai-api".into();
        }
        let (provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, snapshot.to_string()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (
                PRIMARY_SECRET,
                200,
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"draft\"}\n\n".into(),
            ),
        ])
        .await;
        provider.set_model(model)?;
        provider.set_automatic_account_failover(automatic);
        let mut stream = provider.complete(&[], &[], "", None).await?;
        let error = loop {
            if let Err(error) = stream.next().await.expect("missing EOF diagnostic") {
                break error;
            }
        };
        server.await?;
        assert_eq!(error.to_string(), TenantOpenAIHttpsEof.to_string());
        assert_eq!(
            error.is::<TenantOpenAIHttpsEof>(),
            fixed,
            "{model} {automatic}"
        );
        assert!(crate::network_retry::classify_network_interruption(error.as_ref()).is_none());
    }
    Ok(())
}

#[tokio::test]
async fn tenant_https_eof_after_model_denial_never_reopens_the_pool() -> Result<()> {
    use crate::network_retry::test_hooks::{TestNetworkHooks, with_test_network_hooks};
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let mut snapshot: serde_json::Value = serde_json::from_str(&openai_routing_response())?;
    // The denied login outranks the serving one even after sticky affinity.
    snapshot["routing"]["routes"][0]["priority"] = 0.into();
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, snapshot.to_string()),
        (
            "x-jcode-provider: openai\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            PRIMARY_SECRET,
            403,
            r#"{"error":{"message":"Your account does not have access to this model"}}"#.into(),
        ),
        (
            "x-jcode-provider: openai#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            ALTERNATE_SECRET,
            200,
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"draft\"}\n\n".into(),
        ),
    ])
    .await;
    let provider = Arc::new(provider);
    provider.set_model("openai-oauth@a:gpt-future-native-2077")?;
    provider.set_automatic_account_failover(true);
    let mut agent = Agent::new(provider.clone(), Registry::empty());
    let mut hooks = TestNetworkHooks::from_probe_sequence(vec![true]);
    hooks.probe = Arc::new(|| panic!("an accepted pool draft must not enter network recovery"));
    let err = with_test_network_hooks(hooks, agent.run_once_capture("one request"))
        .await
        .unwrap_err();
    server.await?;
    assert!(
        format!("{err:#}")
            .contains(&jcode_provider_core::transport::TenantOpenAIHttpsEof.to_string())
    );
    assert_eq!(provider.serving_account_key().as_deref(), Some("openai:b"));
    Ok(())
}

#[tokio::test]
async fn first_hop_dated_quota_skips_the_primary_credential_lookup_entirely() {
    let mut snapshot: serde_json::Value = serde_json::from_str(&openai_routing_response()).unwrap();
    let primary = &mut snapshot["routing"]["routes"][0];
    primary["priority"] = 0.into();
    primary["known_exhausted"] = true.into();
    primary["unavailable_until_unix_ms"] = 1.into(); // A shorter cooldown has already expired.
    primary["quota_reset_unix_ms"] = (routing::now_unix_ms() + 3_600_000).into();
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, snapshot.to_string()),
        (
            "x-jcode-provider: openai#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (ALTERNATE_SECRET, 200, responses_sse("done")),
    ])
    .await;
    drop(provider.complete(&[], &[], "", None).await.unwrap());
    server.await.unwrap();
    assert_eq!(provider.serving_account_key().as_deref(), Some("openai:b"));
}

#[tokio::test]
async fn first_hop_after_quota_failure_skips_spent_priority_login_until_provider_reset() {
    let mut snapshot: serde_json::Value = serde_json::from_str(&openai_routing_response()).unwrap();
    snapshot["routing"]["routes"][0]["priority"] = 0.into();
    let manifest = serde_json::from_value(snapshot["routing"].clone()).unwrap();
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, snapshot.to_string()),
        ("x-jcode-provider: openai\r\n", 200, serde_json::json!({
            "secret":PRIMARY_SECRET, "routing_revision":1, "expires_at_unix_ms":9999999999999_i64,
        }).to_string()),
        (PRIMARY_SECRET, 429, serde_json::json!({"error":{
            "type":"usage_limit_reached", "message":"Usage limit reached",
            "resets_in_seconds":3600, "retry_after_seconds":30
        }}).to_string()),
        ("x-jcode-provider: openai#2\r\n", 200, credential(ALTERNATE_SECRET)),
        (ALTERNATE_SECRET, 200, responses_sse("done")),
    ])
    .await;
    drop(provider.complete(&[], &[], "", None).await.unwrap());
    server.await.unwrap();
    assert_eq!(provider.serving_account_key().as_deref(), Some("openai:b"));
    let now = routing::now_unix_ms();
    let state = provider.routing_state.read().await.unwrap();
    let first = |delay| {
        state.candidates(&manifest, "openai", now + delay).unwrap()[0]
            .account_key
            .as_str()
    };
    assert_eq!(first(600_000), "openai:b");
    assert_eq!(first(3_601_000), "openai:a");
}

#[tokio::test]
async fn byok_openai_retries_pre_header_503_on_same_account() {
    use futures::StreamExt;
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, openai_routing_response()),
        ("x-jcode-provider: openai\r\n", 200, credential(PRIMARY_SECRET)),
        (PRIMARY_SECRET, 503, "upstream connect error or disconnect/reset before headers. reset reason: connection termination".into()),
        (PRIMARY_SECRET, 200, responses_sse("recovered")),
    ]).await;
    let mut events = provider.complete(&[], &[], "", None).await.unwrap();
    let mut text = String::new();
    while let Some(event) = events.next().await {
        if let StreamEvent::TextDelta(delta) = event.unwrap() {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "recovered");
    server.await.unwrap();
}

pub(super) fn openai_overload_after(frames: impl IntoIterator<Item = serde_json::Value>) -> String {
    let error = serde_json::json!({"type":"error", "error":{
        "type":"service_unavailable_error", "code":"server_is_overloaded",
        "message":"Our servers are currently overloaded. Upstream connection reset."
    }});
    frames
        .into_iter()
        .chain([error])
        .map(|frame| format!("data: {frame}\n\n"))
        .collect()
}

#[tokio::test]
async fn byok_openai_overload_retries_after_reasoning_start_with_prior_tool_history() -> Result<()>
{
    use crate::message::{ContentBlock, Role};
    use futures::StreamExt;
    use serde_json::json;

    // Only this inference is retryable. The prior clock call has already run.
    let history = [
        Message::user("What time is it?"),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "call_prior_clock".into(),
                name: "clock".into(),
                input: json!({"action":"curr_time"}),
                thought_signature: None,
            }]
            .into(),
            timestamp: None,
            tool_duration_ms: None,
        },
        Message::tool_result("call_prior_clock", "2026-12-07T14:20:00+00:00", false),
    ];
    let start = json!({"type":"response.output_item.added", "item":{"type":"reasoning", "id":"rs_1", "summary":[]}});
    for (account, route, request, overloaded) in [
        // Codex uses disabled wire effort for Persistent, without a native clock.
        (
            "openai:a",
            "openai-oauth@a:gpt-6.3-astra",
            "authorization: bearer sk-primary-regression-secret|model|gpt-6.3-astra|effort|disabled",
            openai_overload_after([start.clone()]),
        ),
        // With native timing, the mock also checks the exact prior call and receipt on both POSTs.
        (
            "openai-api",
            "openai-api-key:gpt-6.3-astra",
            "authorization: bearer sk-primary-regression-secret|model|gpt-6.3-astra|effort|persistent-clock-history",
            openai_overload_after([
                json!({"type":"response.output_item.done", "item":{"type":"reasoning_deadline",
                    "id":"rd_1", "deadline":"2026-12-08T14:20:00Z", "reason":"activated"}}),
                json!({"type":"response.output_item.done", "item":{"type":"current_time_reminder",
                    "id":"ctr_1", "current_time":"2026-12-07T14:20:00Z"}}),
                start,
                // The item may close with replay state but no displayed summary.
                json!({"type":"response.output_item.done", "item":{"type":"reasoning",
                    "id":"rs_1", "summary":[], "encrypted_content":"rejected-state"}}),
            ]),
        ),
    ] {
        let mut routing: serde_json::Value = serde_json::from_str(&openai_routing_response())?;
        routing["routing"]["routes"][0]["account_key"] = account.into();
        let (provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, routing.to_string()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (request, 200, overloaded),
            (request, 200, responses_sse("recovered")),
        ])
        .await;
        provider.set_model(route)?;
        provider.set_reasoning_effort("persistent")?;
        let mut stream = provider.complete(&history, &[], "", None).await?;
        let mut text = String::new();
        let mut finished = false;
        while let Some(event) = stream.next().await {
            match event? {
                StreamEvent::TextDelta(delta) => text.push_str(&delta),
                StreamEvent::MessageEnd { .. } => finished = true,
                event @ (StreamEvent::Error { .. }
                | StreamEvent::ThinkingStart
                | StreamEvent::OpenAIReasoning { .. }
                | StreamEvent::ProviderNative { .. }
                | StreamEvent::RetryRollback { .. }) => {
                    panic!("{account} rejected attempt leaked: {event:?}")
                }
                _ => {}
            }
        }
        assert_eq!(text, "recovered", "{account}");
        assert!(finished, "{account}");
        assert_eq!(provider.serving_account_key().as_deref(), Some(account));
        server.await?;
    }
    Ok(())
}

#[tokio::test]
async fn byok_openai_overload_keeps_one_retry_budget_and_one_login() -> Result<()> {
    // A duration in the provider diagnostic is not an HTTP authentication error.
    let error = serde_json::json!({"type":"response.failed", "response":{"error":{
        "type":"server_error", "code":"server_is_overloaded", "retry_after":0,
        "message":"Upstream connection reset after 401ms [server_is_overloaded]"
    }}});
    let attempt = (PRIMARY_SECRET, 200, format!("data: {error}\n\n"));
    let routing = ("get /v1/vault/routing ", 200, openai_routing_response());
    let (provider, server) = openai_mock(vec![
        routing.clone(),
        (
            "x-jcode-provider: openai\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        attempt.clone(),
        attempt.clone(),
        attempt,
        routing,
    ])
    .await;
    let error = provider.complete(&[], &[], "", None).await.err().unwrap();
    assert_eq!(
        error.to_string(),
        crate::network_retry::HOSTED_RETRIES_EXHAUSTED
    );
    assert!(format!("{error:#}").contains("401ms"));
    assert!(!byok_error_should_rotate(&error));
    assert!(crate::network_retry::classify_network_interruption(error.as_ref()).is_none());
    provider.fetch_routing().await?;
    server.await?;
    Ok(())
}

#[tokio::test]
async fn byok_openai_overload_never_replays_visible_summary_text_or_tool_start() -> Result<()> {
    use futures::StreamExt;
    use serde_json::json;

    for (expected, frame) in [
        (
            "summary",
            json!({"type":"response.reasoning_summary_text.delta", "delta":"summary"}),
        ),
        (
            "text",
            json!({"type":"response.output_text.delta", "delta":"text"}),
        ),
        (
            "tool",
            json!({"type":"response.output_item.added", "item":{"type":"function_call",
            "id":"fc_1", "call_id":"call_1", "name":"lookup", "arguments":""}}),
        ),
    ] {
        let (release, gate) = tokio::sync::oneshot::channel();
        let (provider, server) = native_mock(
            "openai",
            vec![
                ("get /v1/vault/routing ", 200, openai_routing_response()),
                (
                    "x-jcode-provider: openai\r\n",
                    200,
                    credential(PRIMARY_SECRET),
                ),
                (PRIMARY_SECRET, 200, openai_overload_after([frame])),
                // Keep listening so an unexpected retry fails the ordered script.
                ("get /v1/vault/routing ", 200, openai_routing_response()),
            ],
            Some(gate),
        )
        .await;
        // The server cannot send the overload until the output is live.
        let mut stream = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut stream = provider.complete(&[], &[], "", None).await?;
            while let Some(event) = stream.next().await {
                let actual = match event? {
                    StreamEvent::ThinkingDelta(delta) if delta == "summary" => "summary",
                    StreamEvent::TextDelta(delta) if delta == "text" => "text",
                    StreamEvent::ToolUseStart { id, name }
                        if id == "call_1" && name == "lookup" =>
                    {
                        "tool"
                    }
                    _ => continue,
                };
                assert_eq!(actual, expected);
                return Ok(stream);
            }
            anyhow::bail!("missing {expected}")
        })
        .await??;
        release.send(()).unwrap();
        let error = match stream.next().await {
            Some(Err(error)) => error.to_string(),
            Some(Ok(StreamEvent::Error { message, .. })) => message,
            other => panic!("expected overload after {expected}, got {other:?}"),
        };
        assert!(error.contains("server_is_overloaded"), "{error}");
        // The outer agent must not undo the provider's post-output boundary.
        assert!(error.contains("connection reset"), "{error}");
        assert!(
            crate::network_retry::classify_message(&error).is_none(),
            "{error}"
        );
        assert!(stream.next().await.is_none());
        provider.fetch_routing().await?;
        server.await?;
    }
    Ok(())
}

#[tokio::test]
async fn byok_anthropic_transient_budget_returns_last_redacted_error_without_rotation() {
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (PRIMARY_SECRET, 529, r#"{"retry_after_seconds":0}"#.into()),
        (PRIMARY_SECRET, 502, r#"{"retry_after_seconds":0}"#.into()),
        (
            PRIMARY_SECRET,
            503,
            format!("provider unavailable {PRIMARY_SECRET} {TEST_GRANT}"),
        ),
    ])
    .await;
    let error = provider.complete(&[], &[], "", None).await.err().unwrap();
    assert_eq!(
        error.to_string(),
        crate::network_retry::HOSTED_RETRIES_EXHAUSTED
    );
    assert!(format!("{error:#}").contains("503"));
    assert!(!format!("{error:#}").contains(PRIMARY_SECRET));
    assert!(!format!("{error:#}").contains(TEST_GRANT));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_openai_late_auth_error_never_replays_after_text() {
    use futures::StreamExt;
    let body = format!(
        "data: {}\n\ndata: {}\n\n",
        serde_json::json!({"type":"response.output_text.delta","delta":"already emitted"}),
        serde_json::json!({"type":"response.failed","response":{"error":{"message":format!("401 {PRIMARY_SECRET} {TEST_GRANT}")}}}),
    );
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, openai_routing_response()),
        (
            "x-jcode-provider: openai\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (PRIMARY_SECRET, 200, body),
    ])
    .await;
    let events: Vec<_> = provider
        .complete(&[], &[], "", None)
        .await
        .unwrap()
        .collect()
        .await;
    assert!(events.iter().any(
        |event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "already emitted")
    ));
    assert!(
        events
            .iter()
            .any(|event| event.is_err() || matches!(event, Ok(StreamEvent::Error { .. })))
    );
    let errors = format!("{events:?}");
    assert!(!errors.contains(PRIMARY_SECRET));
    assert!(!errors.contains(TEST_GRANT));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_openai_native_retry_hint_survives_error_redaction() {
    let mut routing: serde_json::Value = serde_json::from_str(&openai_routing_response()).unwrap();
    routing["routing"]["failover_enabled"] = false.into();
    routing["routing"]["routes"][0]["account_key"] = "openai-api".into();
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, routing.to_string()),
        ("x-jcode-provider: openai\r\n", 200, credential(PRIMARY_SECRET)),
        (PRIMARY_SECRET, 429, serde_json::json!({"retry_after_seconds":30,"message":format!("rate limited {PRIMARY_SECRET} {TEST_GRANT}")}).to_string()),
    ]).await;
    let error = provider.complete(&[], &[], "", None).await.err().unwrap();
    let delay = jcode_provider_core::retry_after::retry_after_from_error(&error).unwrap();
    assert!(delay > std::time::Duration::from_secs(1));
    assert!(delay <= std::time::Duration::from_secs(30));
    assert!(!format!("{error:#}").contains(PRIMARY_SECRET));
    assert!(!format!("{error:#}").contains(TEST_GRANT));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_anthropic_post_output_error_never_retries_or_rolls_back() {
    use futures::StreamExt;
    let body = format!(
        "event: content_block_delta\ndata: {}\n\nevent: error\ndata: {}\n\n",
        serde_json::json!({"index":0,"delta":{"type":"text_delta","text":"partial output"}}),
        serde_json::json!({"type":"overloaded_error","message":format!("429 overloaded connection reset {PRIMARY_SECRET} {TEST_GRANT}")}),
    );
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (PRIMARY_SECRET, 200, body),
    ])
    .await;
    let stream = provider.complete(&[], &[], "", None).await.unwrap();
    let events: Vec<_> = tokio::time::timeout(std::time::Duration::from_secs(2), stream.collect())
        .await
        .expect("tenant stream must never replay partial output");
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Ok(StreamEvent::TextDelta(_))))
            .count(),
        1
    );
    let error = events.iter().find_map(|e| e.as_ref().err()).unwrap();
    assert!(
        crate::network_retry::classify_network_interruption(error.as_ref()).is_none(),
        "{error}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Ok(StreamEvent::RetryRollback { .. })))
    );
    let errors = format!("{events:?}");
    assert!(!errors.contains(PRIMARY_SECRET));
    assert!(!errors.contains(TEST_GRANT));
    server.await.unwrap();
}
