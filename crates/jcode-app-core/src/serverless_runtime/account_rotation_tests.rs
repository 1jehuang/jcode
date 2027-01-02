use super::*;

#[tokio::test]
async fn live_turn_recovers_weekly_oauth_before_any_metered_credential_lookup() -> Result<()> {
    use jcode_provider_core::{QuotaObservation, VaultRoutingManifest};
    use jcode_serverless::gateway::TurnContext;
    let now = routing::now_unix_ms();
    let root = tempfile::tempdir()?;
    let store =
        jcode_serverless::TenantStore::for_tenant(root.path(), TenantId::remote("turn-quota")?)?;
    let mut manifest: VaultRoutingManifest = serde_json::from_value(serde_json::json!({
        "version":1, "failover_enabled":true, "routes":[
            {"provider":"openai", "slot":"openai", "account_key":"openai-api", "priority":2, "auto_switch":true},
            {"provider":"openai", "slot":"openai#2", "account_key":"openai:personal", "priority":1, "auto_switch":true},
            {"provider":"openai", "slot":"openai#3", "account_key":"openai:work", "priority":0, "auto_switch":true}
        ]
    }))?;
    let denial = QuotaObservation::Exhausted {
        observed_unix_ms: now - 120_000,
        reset_unix_ms: now + 3_600_000,
    };
    manifest.routes[1].set_quota_observation(denial);
    let snapshot = serde_json::json!({"routing_revision":1, "routing":manifest}).to_string();
    let (mut provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, snapshot.clone()),
        (
            "x-jcode-provider: openai#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (ALTERNATE_SECRET, 200, responses_sse("personal")),
        // A later turn has no new probe. The proxy still has the old wall.
        ("get /v1/vault/routing ", 200, snapshot),
        (
            "x-jcode-provider: openai#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (ALTERNATE_SECRET, 200, responses_sse("personal-pinned")),
    ])
    .await;
    provider.routing_state = Arc::new(routing::Health::Shared(store.clone()));
    provider
        .routing_state
        .update(|state| {
            state.mark_success(&manifest.routes[0], now - 120_000);
            state.mark_exhausted(&manifest.routes[1], now + 86_400_000, now - 90_000);
        })
        .await?;
    let turn: TurnContext = serde_json::from_value(serde_json::json!({
        "allow_account_failover":true, "account_quota":{
            "openai:personal":QuotaObservation::Headroom { observed_unix_ms: now-1_000, valid_until_unix_ms: now+60_000 },
            "openai:work":denial,
            "openai:unregistered":QuotaObservation::Headroom { observed_unix_ms: now-2_000, valid_until_unix_ms: now+60_000 }
        }
    }))?;
    provider.set_model("openai-oauth@personal:gpt-future-native-2077")?;
    provider.set_automatic_account_failover(turn.allow_account_failover);
    provider.set_turn_quota(&turn.account_quota);
    drop(provider.fork().complete(&[], &[], "", None).await?);
    assert_eq!(
        provider.serving_account_key().as_deref(),
        Some("openai:personal")
    );
    provider.turn_quota = Default::default();
    provider.set_automatic_account_failover(false);
    provider.routing_state = Arc::new(routing::Health::Shared(store.clone()));
    drop(provider.complete(&[], &[], "", None).await?);
    server.await?;
    let restarted = routing::Health::Shared(store).read().await?;
    assert!(manifest.routes[1].quota_exhausted_at(now + 600_000));
    assert!(restarted.ready(&manifest.routes[1], now + 600_000));
    Ok(())
}

#[tokio::test]
async fn model_only_403_rotates_only_with_consent_and_leaves_sibling_models_ready() -> Result<()> {
    for automatic in [false, true] {
        let mut steps = vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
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
        ];
        if automatic {
            steps.extend([
                (
                    "x-jcode-provider: openai#2\r\n",
                    200,
                    credential(ALTERNATE_SECRET),
                ),
                (ALTERNATE_SECRET, 200, responses_sse("alternate")),
            ]);
        }
        steps.extend([
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (
                "sk-primary-regression-secret|model|gpt-future-sibling-2077",
                200,
                responses_sse("sibling"),
            ),
        ]);
        let (provider, server) = openai_mock(steps).await;
        provider.set_model("openai-oauth@a:gpt-future-native-2077")?;
        provider.set_automatic_account_failover(automatic);
        let first = provider.complete(&[], &[], "", None).await;
        if automatic {
            drop(first?);
            assert_eq!(provider.serving_account_key().as_deref(), Some("openai:b"));
        } else {
            let err = first.err().expect("a pinned model may not rotate");
            assert!(err.to_string().contains("403"), "{err}");
        }
        provider.set_model("openai-oauth@a:gpt-future-sibling-2077")?;
        provider.set_automatic_account_failover(false);
        drop(provider.complete(&[], &[], "", None).await?);
        server.await?;
        assert_eq!(provider.serving_account_key().as_deref(), Some("openai:a"));
    }
    Ok(())
}

#[tokio::test]
async fn byok_automatic_source_rotates_but_manual_pin_does_not() {
    use futures::StreamExt;
    for automatic in [false, true] {
        let mut steps = vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (
                "sk-primary-regression-secret|model|gpt-future-native-2077|effort|high",
                429,
                "rate limit exceeded".into(),
            ),
        ];
        if automatic {
            steps.extend([
                (
                    "x-jcode-provider: openai#2\r\n",
                    200,
                    credential(ALTERNATE_SECRET),
                ),
                (
                    "sk-alternate-regression-secret|model|gpt-future-native-2077|effort|high",
                    200,
                    responses_sse("rotated"),
                ),
            ]);
        }
        let (provider, server) = openai_mock(steps).await;
        provider
            .set_model("openai-oauth@a:gpt-future-native-2077")
            .unwrap();
        provider.set_automatic_account_failover(automatic);
        provider.set_reasoning_effort("high").unwrap();
        let result = provider.complete(&[], &[], "", None).await;
        if automatic {
            let events: Vec<_> = result.unwrap().collect().await;
            assert!(events.iter().any(
                |event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "rotated")
            ));
        } else {
            assert!(result.is_err());
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn byok_fork_retries_short_burst_before_touching_an_alternate() {
    use futures::StreamExt;
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, openai_routing_response()),
        (
            "x-jcode-provider: openai\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            PRIMARY_SECRET,
            429,
            r#"{"error":{"message":"Too many requests"},"retry_after_seconds":1}"#.into(),
        ),
        (PRIMARY_SECRET, 200, responses_sse("recovered")),
    ])
    .await;
    provider.set_retry_recoverable_rate_limits(true);
    let fork = provider.fork();
    provider.set_retry_recoverable_rate_limits(false);
    let events = fork
        .complete(&[], &[], "", None)
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    server.await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Ok(StreamEvent::TextDelta(t)) if t == "recovered"))
    );
    assert_eq!(fork.serving_account_key().as_deref(), Some("openai:a"));
}

#[tokio::test]
async fn byok_primary_without_rotation_obeys_its_previous_cooldown() {
    let mut manifest: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
    manifest["routing"]["failover_enabled"] = false.into();
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, manifest.to_string()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (PRIMARY_SECRET, 429, "rate limited".into()),
        ("get /v1/vault/routing ", 200, manifest.to_string()),
    ])
    .await;
    let first = provider.complete(&[], &[], "", None).await.err().unwrap();
    assert!(first.to_string().contains("429"));
    let second = provider
        .fork()
        .complete(&[], &[], "", None)
        .await
        .err()
        .unwrap();
    server.await.unwrap();
    assert!(second.to_string().contains("cooling down"));
}

#[tokio::test]
async fn pinned_account_preserves_a_verified_plan_reset_across_gateway_generations() -> Result<()> {
    // Same HTTP status and human text, but only the first response actually
    // confirms an account-wide plan reset. Never infer it from a 429 alone.
    for (kind, expected) in [
        ("usage_limit_reached", VaultRouteError::Exhausted),
        ("rate_limit_error", VaultRouteError::CoolingDown),
    ] {
        let root = tempfile::tempdir()?;
        let store =
            || jcode_serverless::TenantStore::for_tenant(root.path(), TenantId::remote("plan")?);
        let error = serde_json::json!({"error": {
            "type": kind, "message": "The usage limit has been reached", "resets_in_seconds": 3600
        }});
        let (mut provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 429, error.to_string()),
            // A new turn may refresh metadata, but must not fetch a second
            // secret, rerun inference, or silently spend a different account.
            ("get /v1/vault/routing ", 200, openai_routing_response()),
        ])
        .await;
        provider.routing_state = Arc::new(routing::Health::Shared(store()?));
        provider.set_model("openai-oauth@a:gpt-future-native-2077")?;
        let first = provider.complete(&[], &[], "", None).await.err().unwrap();
        assert_eq!(
            jcode_provider_core::retry_after::quota_reset_unix_ms_from_error(&first).is_some(),
            kind == "usage_limit_reached",
            "{first}"
        );
        provider.routing_state = Arc::new(routing::Health::Shared(store()?));
        let next = provider.complete(&[], &[], "", None).await.err().unwrap();
        server.await?;
        assert_eq!(next.downcast_ref(), Some(&expected), "{next}");
        assert!(provider.serving_account_key().is_none());
    }
    Ok(())
}

#[tokio::test]
async fn other_generation_cooldown_prevents_pinned_and_pooled_lookup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store =
        || jcode_serverless::TenantStore::for_tenant(root.path(), TenantId::remote("overlap")?);
    let health = routing::Health::Shared(store()?);
    let snapshot: RoutingSnapshot = serde_json::from_str(&routing_response())?;
    let manifest = snapshot.routing.unwrap();
    let (mut provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            ALTERNATE_SECRET,
            200,
            r#"{"content":[],"stop_reason":"end_turn"}"#.into(),
        ),
    ])
    .await;
    provider.routing_state = Arc::new(routing::Health::Shared(store()?));
    provider.set_model("claude-oauth@a:claude-sonnet-4-6")?;
    let now = routing::now_unix_ms();
    assert!(
        provider
            .routing_state
            .read()
            .await?
            .ready(&manifest.routes[0], now)
    );
    health
        .update(|s| s.mark_unavailable(&manifest.routes[0], now + 300_000, now))
        .await?;
    let err = provider.complete(&[], &[], "", None).await.err().unwrap();
    assert_eq!(err.downcast_ref(), Some(&VaultRouteError::CoolingDown));
    provider.set_automatic_account_failover(true);
    drop(provider.fork().complete(&[], &[], "", None).await?);
    server.await?;
    assert_eq!(provider.serving_account_key().as_deref(), Some("claude:b"));
    let latest = health.read().await?;
    assert!(!latest.ready(&manifest.routes[0], now + 299_999));
    assert!(latest.ready(&manifest.routes[1], now));
    Ok(())
}

#[test]
fn byok_rotation_only_handles_account_specific_failures() {
    for message in [
        "429 rate limited",
        "401 unauthorized",
        "usage_limit_reached",
    ] {
        assert!(byok_error_should_rotate(&anyhow::anyhow!(message)));
    }
    for message in [
        "OpenAI API error 400 Bad Request: invalid parameter rate_limit",
        "Anthropic API error (404 Not Found): 401 unauthorized",
        "OpenAI API error 503 Service Unavailable: quota",
        "413 context length exceeded",
        "429 context window exceeded",
        "connection reset",
        "timeout",
        "invalid request",
    ] {
        assert!(!byok_error_should_rotate(&anyhow::anyhow!(message)));
    }
    let transport = reqwest::Client::new().get("http://[").build().unwrap_err();
    assert!(!byok_error_should_rotate(&anyhow::Error::new(transport)));
}

#[tokio::test]
async fn byok_429_rotates_to_alternate_and_returns_events() {
    use futures::StreamExt;
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (PRIMARY_SECRET, 429, "rate limited".to_string()),
        (
            "x-jcode-provider: anthropic#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            ALTERNATE_SECRET,
            200,
            serde_json::json!({
                "content": [{"type": "text", "text": "alternate succeeded"}],
                "stop_reason": "end_turn"
            })
            .to_string(),
        ),
    ])
    .await;
    let mut events = provider.complete(&[], &[], "", None).await.unwrap();
    let mut text = String::new();
    let mut ended = false;
    let mut connection = false;
    while let Some(event) = events.next().await {
        match event.unwrap() {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::MessageEnd { stop_reason } => {
                ended = stop_reason.as_deref() == Some("end_turn")
            }
            StreamEvent::ConnectionType { .. } => connection = true,
            _ => {}
        }
    }
    assert_eq!(text, "alternate succeeded");
    assert!(ended);
    assert!(
        connection,
        "native connection metadata must not be discarded"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn byok_nonretryable_error_does_not_rotate_or_leak_secrets() {
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            PRIMARY_SECRET,
            400,
            format!("invalid request {PRIMARY_SECRET} {TEST_GRANT}"),
        ),
    ])
    .await;
    let error = match provider.complete(&[], &[], "", None).await {
        Err(error) => format!("{error:#}"),
        Ok(_) => panic!("expected nonretryable upstream error"),
    };
    assert!(error.contains("400"));
    assert!(error.contains("invalid request"));
    assert!(!error.contains(PRIMARY_SECRET));
    assert!(!error.contains(TEST_GRANT));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_missing_alternate_preserves_last_upstream_error_without_secrets() {
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            PRIMARY_SECRET,
            429,
            format!("rate limited {PRIMARY_SECRET} {TEST_GRANT}"),
        ),
        (
            "x-jcode-provider: anthropic#2\r\n",
            404,
            format!("missing {ALTERNATE_SECRET} {TEST_GRANT}"),
        ),
    ])
    .await;
    let error = match provider.complete(&[], &[], "", None).await {
        Err(error) => format!("{error:#}"),
        Ok(_) => panic!("expected final upstream error"),
    };
    assert!(error.contains("429"));
    assert!(error.contains("rate limited"));
    for secret in [PRIMARY_SECRET, ALTERNATE_SECRET, TEST_GRANT] {
        assert!(!error.contains(secret));
    }
    server.await.unwrap();
}

#[tokio::test]
async fn byok_missing_primary_does_not_expose_proxy_body() {
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            404,
            format!("{PRIMARY_SECRET} {TEST_GRANT}"),
        ),
    ])
    .await;
    let error = match provider.complete(&[], &[], "", None).await {
        Err(error) => format!("{error:#}"),
        Ok(_) => panic!("expected missing credential"),
    };
    assert!(error.contains("404"));
    assert!(!error.contains(PRIMARY_SECRET));
    assert!(!error.contains(TEST_GRANT));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_legacy_manual_disabled_and_unknown_versions_never_guess_alternates() {
    for policy in [
        "legacy",
        "manual-source",
        "manual-target",
        "disabled",
        "version",
    ] {
        let mut snapshot: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
        match policy {
            "manual-source" => snapshot["routing"]["routes"][0]["auto_switch"] = false.into(),
            "manual-target" => snapshot["routing"]["routes"][1]["auto_switch"] = false.into(),
            "disabled" => snapshot["routing"]["failover_enabled"] = false.into(),
            "version" => snapshot["routing"]["version"] = 99.into(),
            _ => {}
        }
        let (provider, server) = byok_mock(vec![
            (
                "get /v1/vault/routing ",
                if policy == "legacy" { 404 } else { 200 },
                snapshot.to_string(),
            ),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 429, "rate limited".into()),
        ])
        .await;
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        assert!(error.to_string().contains("429"), "{policy}: {error}");
        server.await.unwrap();
    }
}

#[tokio::test]
async fn byok_retry_hint_survives_sanitized_upstream_error() {
    let mut snapshot: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
    snapshot["routing"]["routes"][1]["auto_switch"] = false.into();
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, snapshot.to_string()),
        ("x-jcode-provider: anthropic\r\n", 200, credential(PRIMARY_SECRET)),
        (PRIMARY_SECRET, 429, serde_json::json!({"retry_after_seconds": 30, "message": format!("rate limited {PRIMARY_SECRET}")}).to_string()),
    ]).await;
    let error = provider.complete(&[], &[], "", None).await.err().unwrap();
    let delay = jcode_provider_core::retry_after::retry_after_from_error(&error).unwrap();
    assert!(delay > std::time::Duration::from_secs(1));
    assert!(delay <= std::time::Duration::from_secs(30));
    assert!(!error.to_string().contains(PRIMARY_SECRET));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_context_error_never_rotates_even_with_pool_consent() {
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (PRIMARY_SECRET, 413, "context length exceeded".into()),
    ])
    .await;
    assert!(
        provider
            .complete(&[], &[], "", None)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("413")
    );
    server.await.unwrap();
}

#[tokio::test]
async fn byok_success_and_cooldown_survive_forks_and_slot_reordering() {
    let mut reordered: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
    reordered["routing_revision"] = 2.into();
    reordered["routing"]["routes"][0]["slot"] = "anthropic#2".into();
    reordered["routing"]["routes"][1]["slot"] = "anthropic".into();
    let success = serde_json::json!({"content": [], "stop_reason": "end_turn"}).to_string();
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            PRIMARY_SECRET,
            429,
            r#"{"retry_after_seconds":30,"message":"rate limited"}"#.into(),
        ),
        (
            "x-jcode-provider: anthropic#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (ALTERNATE_SECRET, 200, success.clone()),
        ("get /v1/vault/routing ", 200, reordered.to_string()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            serde_json::json!({"secret": ALTERNATE_SECRET, "routing_revision": 2}).to_string(),
        ),
        (ALTERNATE_SECRET, 200, success),
    ])
    .await;
    drop(provider.complete(&[], &[], "", None).await.unwrap());
    drop(provider.fork().complete(&[], &[], "", None).await.unwrap());
    server.await.unwrap();
}

#[tokio::test]
async fn byok_priority_and_known_exhaustion_precede_manifest_order() {
    let mut snapshot: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
    snapshot["routing"]["routes"][0]["known_exhausted"] = true.into();
    snapshot["routing"]["routes"][1]["priority"] = 0.into();
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, snapshot.to_string()),
        (
            "x-jcode-provider: anthropic#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            ALTERNATE_SECRET,
            200,
            serde_json::json!({"content": [], "stop_reason":"end_turn"}).to_string(),
        ),
    ])
    .await;
    drop(provider.complete(&[], &[], "", None).await.unwrap());
    server.await.unwrap();
}
