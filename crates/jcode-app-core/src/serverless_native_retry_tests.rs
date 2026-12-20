//! Wire-level retry, post-output and redaction boundaries for tenant inference.
use super::*;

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
    let state = provider.routing_state.lock().unwrap();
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
        serde_json::json!({"type":"overloaded_error","message":format!("429 overloaded {PRIMARY_SECRET} {TEST_GRANT}")}),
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
    assert!(events.iter().any(Result::is_err));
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
