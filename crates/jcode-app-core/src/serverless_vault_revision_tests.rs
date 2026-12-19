use super::*;

#[tokio::test]
async fn byok_only_explicit_oauth_get_renewal_failure_can_request_sync() {
    let renewal = "credential refresh unavailable";
    for (status, body, oauth, rejected, repair) in [
        (503, renewal, Some(true), None, true),
        (503, renewal, Some(true), Some("old"), false),
        (503, renewal, Some(false), None, false),
        (503, renewal, None, None, false),
        (503, "proxy down sk-private", Some(true), None, false),
        (403, renewal, Some(true), None, false),
        (502, renewal, Some(true), None, false),
        (404, renewal, Some(true), None, false),
    ] {
        let mut steps = vec![("x-jcode-provider: anthropic\r\n", status, body.into())];
        if repair || status == 404 {
            steps.push(("get /v1/vault/routing ", 200, routing_response()));
        }
        let (provider, server) = byok_mock(steps).await;
        let err = provider
            .fetch_secret_slot_with("anthropic", Some(1), oauth, rejected)
            .await
            .err()
            .unwrap();
        assert_eq!(
            err.downcast_ref::<VaultRouteError>(),
            repair.then_some(&VaultRouteError::RenewalUnavailable)
        );
        assert_eq!(
            err.to_string().contains("no BYOK credential"),
            status == 404
        );
        assert!(!err.to_string().contains("sk-private"));
        server.await.unwrap();
    }

    let (provider, server) = byok_mock(vec![
        ("x-jcode-provider: anthropic\r\n", 503, renewal.into()),
        ("get /v1/vault/routing ", 200, routing_response()),
    ])
    .await;
    let err = provider
        .fetch_secret_slot_with("anthropic", Some(0), Some(true), None)
        .await
        .err()
        .unwrap();
    assert_eq!(err.downcast_ref(), Some(&VaultRouteError::RevisionChanged));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_mid_turn_sync_rechecks_the_original_account_not_the_old_slot() {
    use futures::StreamExt;
    for automatic in [false, true] {
        let mut missing: serde_json::Value =
            serde_json::from_str(&openai_routing_response()).unwrap();
        missing["routing_revision"] = 2.into();
        missing["routing"]["routes"][0]["account_key"] = "openai:other".into();
        let mut restored = missing.clone();
        restored["routing_revision"] = 3.into();
        restored["routing"]["routes"][1]["account_key"] = "openai:a".into();
        restored["routing"]["routes"][0]["auto_switch"] = false.into();
        let (provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 200, responses_sse("first")),
            ("get /v1/vault/routing ", 200, missing.to_string()),
            ("get /v1/vault/routing ", 200, restored.to_string()),
            (
                "x-jcode-provider: openai#2\r\n",
                200,
                serde_json::json!({"secret": ALTERNATE_SECRET, "routing_revision": 3}).to_string(),
            ),
            (
                "sk-alternate-regression-secret|model|gpt-future-native-2077",
                200,
                responses_sse("continued"),
            ),
        ])
        .await;
        provider
            .set_model("openai-oauth@a:gpt-future-native-2077")
            .unwrap();
        provider.set_automatic_account_failover(automatic);
        for expected in ["first", "continued"] {
            let events: Vec<_> = provider
                .complete(&[], &[], "", None)
                .await
                .unwrap()
                .collect()
                .await;
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, Ok(StreamEvent::TextDelta(t)) if t == expected))
            );
            assert_eq!(provider.serving_account_key().as_deref(), Some("openai:a"));
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn byok_deleted_slot_rebinds_only_after_proving_a_new_manifest() {
    use futures::StreamExt;
    let mut restored: serde_json::Value = serde_json::from_str(&openai_routing_response()).unwrap();
    restored["routing_revision"] = 2.into();
    restored["routing"]["routes"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    restored["routing"]["routes"][0]["slot"] = "openai".into();
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, openai_routing_response()),
        ("x-jcode-provider: openai#2\r\n", 404, "deleted".into()),
        ("get /v1/vault/routing ", 200, restored.to_string()),
        ("get /v1/vault/routing ", 200, restored.to_string()),
        (
            "x-jcode-provider: openai\r\n",
            200,
            serde_json::json!({"secret": ALTERNATE_SECRET, "routing_revision": 2}).to_string(),
        ),
        (ALTERNATE_SECRET, 200, responses_sse("moved")),
    ])
    .await;
    provider
        .set_model("openai-oauth@b:gpt-future-native-2077")
        .unwrap();
    let events: Vec<_> = provider
        .complete(&[], &[], "", None)
        .await
        .unwrap()
        .collect()
        .await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Ok(StreamEvent::TextDelta(t)) if t == "moved"))
    );
    assert_eq!(provider.serving_account_key().as_deref(), Some("openai:b"));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_unbound_revision_conflict_never_selects_another_primary() {
    for model in [
        "gpt-future-native-2077",
        "openai-oauth:gpt-future-native-2077",
    ] {
        let (provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                serde_json::json!({"secret": "wrong-account", "routing_revision": 2}).to_string(),
            ),
        ])
        .await;
        provider.set_model(model).unwrap();
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        assert_eq!(
            error.downcast_ref::<VaultRouteError>(),
            Some(&VaultRouteError::RevisionChanged)
        );
        assert!(provider.serving_account_key().is_none());
        server.await.unwrap();
    }
}

#[tokio::test]
async fn byok_revision_race_resolves_pin_again_before_inference() {
    use futures::StreamExt;
    let mut reordered: serde_json::Value =
        serde_json::from_str(&openai_routing_response()).unwrap();
    reordered["routing_revision"] = 2.into();
    reordered["routing"]["routes"][0]["slot"] = "openai#2".into();
    reordered["routing"]["routes"][1]["slot"] = "openai".into();
    reordered["routing"]["routes"][1]["account_key"] = "openai-api".into();
    reordered["routing"]["routes"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, openai_routing_response()),
        (
            "x-jcode-provider: openai\r\n",
            200,
            serde_json::json!({"secret": "wrong-account", "routing_revision": 2}).to_string(),
        ),
        ("get /v1/vault/routing ", 200, reordered.to_string()),
        (
            "x-jcode-provider: openai#2\r\n",
            200,
            serde_json::json!({"secret": PRIMARY_SECRET, "routing_revision": 2}).to_string(),
        ),
        (PRIMARY_SECRET, 200, responses_sse("correct")),
    ])
    .await;
    provider
        .set_model("openai-oauth@a:gpt-future-native-2077")
        .unwrap();
    provider.set_automatic_account_failover(true);
    let events: Vec<_> = provider
        .complete(&[], &[], "", None)
        .await
        .unwrap()
        .collect()
        .await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Ok(StreamEvent::TextDelta(t)) if t == "correct"))
    );
    server.await.unwrap();
}

#[tokio::test]
async fn byok_revision_mismatch_never_sends_secret_upstream() {
    for credential in [
        serde_json::json!({"secret": PRIMARY_SECRET, "routing_revision": 2}),
        serde_json::json!({"secret": PRIMARY_SECRET}),
    ] {
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, routing_response()),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                credential.to_string(),
            ),
        ])
        .await;
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        assert!(error.to_string().contains("revision changed"));
        assert!(!error.to_string().contains(PRIMARY_SECRET));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn byok_alternate_revision_race_stops_before_using_reordered_secret() {
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (PRIMARY_SECRET, 429, "rate limited".into()),
        (
            "x-jcode-provider: anthropic#2\r\n",
            200,
            serde_json::json!({"secret": ALTERNATE_SECRET, "routing_revision": 2}).to_string(),
        ),
    ])
    .await;
    let error = provider.complete(&[], &[], "", None).await.err().unwrap();
    assert_eq!(
        error.downcast_ref::<VaultRouteError>(),
        Some(&VaultRouteError::RevisionChanged)
    );
    server.await.unwrap();
}
