//! A tenant can upload a new snapshot while the first model request is in flight.
use super::*;
use futures::StreamExt;
use serde_json::{Value, json};

const ROUTING: &str = "get /v1/vault/routing ";
const MOVED: &str = "get /v1/vault/credential |slot|openai#2";
const PIN: &str = "openai-oauth@a:gpt-future-native-2077";
const MODEL_REQUEST: &str = "sk-alternate-regression-secret|model|gpt-future-native-2077";
const WRONG_SECRET: &str = "sk-wrong-paid-account";

fn reordered() -> Value {
    let mut next: Value = serde_json::from_str(&openai_routing_response()).unwrap();
    next["routing_revision"] = 2.into();
    next["routing"]["routes"][0]["account_key"] = "openai-api".into();
    next["routing"]["routes"][1]["account_key"] = "openai:a".into();
    next
}

fn snapshot(secret: &str) -> String {
    json!({"secret":secret, "routing_revision":2}).to_string()
}

fn rejected_then_moved(next: &Value, account_id: Option<&str>) -> Vec<(&'static str, u16, String)> {
    vec![
        (ROUTING, 200, openai_routing_response()),
        (
            "get /v1/vault/credential |slot|openai",
            200,
            json!({"secret":PRIMARY_SECRET, "routing_revision":1, "account_id":account_id})
                .to_string(),
        ),
        (
            PRIMARY_SECRET,
            401,
            format!("token expired {PRIMARY_SECRET} {TEST_GRANT}"),
        ),
        // The old slot now contains an API key, not the rejected OAuth login.
        (
            "post /v1/vault/credential/refresh |rejected|sk-primary-regression-secret|slot|openai",
            200,
            snapshot(WRONG_SECRET),
        ),
        (ROUTING, 200, next.to_string()),
    ]
}

fn assert_redacted(detail: &str) {
    for secret in [PRIMARY_SECRET, ALTERNATE_SECRET, WRONG_SECRET, TEST_GRANT] {
        assert!(!detail.contains(secret));
    }
}

#[tokio::test]
async fn byok_renewal_reorder_never_reuses_rejected_access_or_refreshes_twice() -> Result<()> {
    for (secret, status) in [
        (PRIMARY_SECRET, 401),
        (ALTERNATE_SECRET, 401),
        (ALTERNATE_SECRET, 429),
    ] {
        let next = reordered();
        let mut steps = rejected_then_moved(&next, None);
        steps.push((MOVED, 200, snapshot(secret)));
        if secret != PRIMARY_SECRET {
            steps.push((
                MODEL_REQUEST,
                status,
                format!("{status} {PRIMARY_SECRET} {ALTERNATE_SECRET} {TEST_GRANT}"),
            ));
        }
        // An extra inference, forced refresh or lookup of the new paid key fails this probe.
        steps.push((ROUTING, 200, next.to_string()));
        let (provider, server) = openai_mock(steps).await;
        provider.set_model(PIN)?;
        provider.set_automatic_account_failover(true);
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        let probe = provider.fetch_routing().await;
        server.await?;
        probe?;
        let detail = format!("{error:#}");
        assert!(detail.contains(&status.to_string()));
        assert_redacted(&detail);
        assert!(provider.serving_account_key().is_none());
    }
    Ok(())
}

#[tokio::test]
async fn byok_renewal_reorder_rejects_stale_or_unavailable_pin_without_repost() -> Result<()> {
    for (case, expected) in [
        ("stale", VaultRouteError::RevisionChanged),
        ("removed", VaultRouteError::RenewalUnavailable),
        ("exhausted", VaultRouteError::Exhausted),
    ] {
        let mut next = reordered();
        match case {
            "stale" => next = serde_json::from_str(&openai_routing_response())?,
            "removed" => next["routing"]["routes"][1]["account_key"] = "openai:b".into(),
            _ => next["routing"]["routes"][1]["known_exhausted"] = true.into(),
        }
        let mut steps = rejected_then_moved(&next, None);
        steps.push((ROUTING, 200, next.to_string()));
        let (provider, server) = openai_mock(steps).await;
        provider.set_model(PIN)?;
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        provider.fetch_routing().await?;
        server.await?;
        assert_eq!(error.downcast_ref(), Some(&expected), "{case}");
        assert_redacted(&format!("{error:#}"));
        assert!(provider.serving_account_key().is_none());
    }
    Ok(())
}

#[tokio::test]
async fn byok_renewal_reorder_does_not_retarget_an_unbound_login() -> Result<()> {
    for model in [
        "gpt-future-native-2077",
        "openai-oauth:gpt-future-native-2077",
    ] {
        // The last routing GET in the script must be this test's own probe.
        let (provider, server) = openai_mock(rejected_then_moved(&reordered(), None)).await;
        provider.set_model(model)?;
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        provider.fetch_routing().await?;
        server.await?;
        assert_eq!(
            error.downcast_ref(),
            Some(&VaultRouteError::RevisionChanged)
        );
        assert_redacted(&format!("{error:#}"));
        assert!(provider.serving_account_key().is_none());
    }
    Ok(())
}

#[tokio::test]
async fn byok_renewal_reorder_requires_the_same_known_chatgpt_account_id() -> Result<()> {
    // The user may reuse a local label after signing into a different account.
    for id in [Some("account-a"), Some("account-b"), None] {
        let next = reordered();
        let mut steps = rejected_then_moved(&next, Some("account-a"));
        steps.push((
            MOVED,
            200,
            json!({"secret":ALTERNATE_SECRET, "routing_revision":2, "account_id":id}).to_string(),
        ));
        if id == Some("account-a") {
            steps.push((
                "chatgpt-account-id: account-a\r\n",
                200,
                responses_sse("continued"),
            ));
        }
        steps.push((ROUTING, 200, next.to_string()));
        let (provider, server) = openai_mock(steps).await;
        provider.set_model(PIN)?;
        let result = provider.complete(&[], &[], "", None).await;
        let probe = provider.fetch_routing().await;
        server.await?;
        probe?;
        if id == Some("account-a") {
            drop(result?);
            assert_eq!(provider.serving_account_key().as_deref(), Some("openai:a"));
        } else {
            let error = result.err().unwrap();
            assert_eq!(
                error.downcast_ref(),
                Some(&VaultRouteError::RenewalUnavailable)
            );
            assert!(provider.serving_account_key().is_none());
            assert_redacted(&format!("{error:#}"));
        }
    }
    Ok(())
}

#[tokio::test]
async fn byok_renewal_only_probes_metadata_on_the_exact_proxy_failure() -> Result<()> {
    let renewal = "credential refresh unavailable";
    for (status, body, probe) in [
        (503, renewal, true),
        (503, "outage", false),
        (403, renewal, false),
    ] {
        let routing = openai_routing_response();
        let mut steps = vec![
            (ROUTING, 200, routing.clone()),
            (
                "get /v1/vault/credential |slot|openai",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 401, "token expired".into()),
            (
                "post /v1/vault/credential/refresh |rejected|sk-primary-regression-secret|slot|openai",
                status,
                body.into(),
            ),
        ];
        if probe {
            steps.push((ROUTING, 200, routing.clone()));
        }
        steps.push((ROUTING, 200, routing));
        let (provider, server) = openai_mock(steps).await;
        provider.set_model(PIN)?;
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        provider.fetch_routing().await?;
        server.await?;
        assert_eq!(error.to_string(), "auth proxy OAuth renewal unavailable");
        assert!(format!("{error:#}").contains("401"));
        assert_redacted(&format!("{error:#}"));
    }
    Ok(())
}

#[tokio::test]
async fn byok_renewal_reorder_accepts_fresh_login_without_replaying_committed_output() -> Result<()>
{
    let next = reordered();
    let mut steps = rejected_then_moved(&next, None);
    let body = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"type":"response.output_text.delta","delta":"committed"}),
        json!({"type":"response.failed","response":{"error":{"message":format!("401 {PRIMARY_SECRET} {ALTERNATE_SECRET} {TEST_GRANT}")}}}),
    );
    steps.extend([
        (MOVED, 200, snapshot(ALTERNATE_SECRET)),
        (MODEL_REQUEST, 200, body),
        (ROUTING, 200, next.to_string()),
    ]);
    let (release, gate) = tokio::sync::oneshot::channel();
    let (provider, server) = native_mock("openai", steps, Some(gate)).await;
    provider.set_model(PIN)?;
    provider.set_automatic_account_failover(true);
    let mut events = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut events = provider.complete(&[], &[], "", None).await?;
        while let Some(event) = events.next().await {
            if let StreamEvent::TextDelta(text) = event? {
                assert_eq!(text, "committed");
                return Ok(events);
            }
        }
        anyhow::bail!("missing committed output")
    })
    .await??;
    release.send(()).unwrap();
    let error = match events.next().await {
        Some(Err(error)) => error.to_string(),
        Some(Ok(StreamEvent::Error { message, .. })) => message,
        _ => anyhow::bail!("expected a late authentication error"),
    };
    assert!(error.contains("401"));
    assert_redacted(&error);
    assert!(events.next().await.is_none());
    assert_eq!(provider.serving_account_key().as_deref(), Some("openai:a"));
    provider.fetch_routing().await?;
    server.await?;
    Ok(())
}

#[tokio::test]
async fn byok_renewal_reorder_recovers_when_the_old_slot_is_now_revoked() -> Result<()> {
    let mut next: Value = serde_json::from_str(&routing_response())?;
    next["routing_revision"] = 2.into();
    next["routing"]["routes"][0]["account_key"] = "claude:b".into();
    next["routing"]["routes"][1]["account_key"] = "claude:a".into();
    let (provider, server) = byok_mock(vec![
        (ROUTING, 200, routing_response()),
        ("get /v1/vault/credential |slot|anthropic", 200, credential(PRIMARY_SECRET)),
        (PRIMARY_SECRET, 401, "token expired".into()),
        ("post /v1/vault/credential/refresh |rejected|sk-primary-regression-secret|slot|anthropic", 503, "credential refresh unavailable".into()),
        (ROUTING, 200, next.to_string()),
        (ROUTING, 200, next.to_string()),
        ("get /v1/vault/credential |slot|anthropic#2", 200, snapshot(ALTERNATE_SECRET)),
        (ALTERNATE_SECRET, 200, json!({"content":[{"text":"continued"}]}).to_string()),
    ]).await;
    provider.set_model("claude-oauth@a:claude-sonnet-4-6")?;
    let events: Vec<_> = provider.complete(&[], &[], "", None).await?.collect().await;
    server.await?;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "continued"))
    );
    assert_eq!(provider.serving_account_key().as_deref(), Some("claude:a"));
    Ok(())
}

#[tokio::test]
async fn byok_openai_exact_legacy_oauth_refreshes_same_slot_once_on_initial_401() {
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, openai_routing_response()),
        ("x-jcode-provider: openai#2\r\n", 200, credential(PRIMARY_SECRET)),
        ("authorization: bearer sk-primary-regression-secret|model|gpt-future-native-2077", 401, "token expired".into()),
        ("post /v1/vault/credential/refresh |rejected|sk-primary-regression-secret|slot|openai#2", 200,
            serde_json::json!({"secret":ALTERNATE_SECRET,"routing_revision":1,"account_id":"renewed-account"}).to_string()),
        ("authorization: bearer sk-alternate-regression-secret|model|gpt-future-native-2077", 200, responses_sse("renewed native response")),
    ]).await;
    provider
        .set_model("openai-oauth@b:gpt-future-native-2077")
        .unwrap();
    let events: Vec<_> = provider
        .complete(&[], &[], "", None)
        .await
        .unwrap()
        .collect()
        .await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert!(events.iter().any(|event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "renewed native response")));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_anthropic_expired_403_renews_the_pinned_slot_once() {
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        ("x-jcode-provider: anthropic#2\r\n", 200, credential(PRIMARY_SECRET)),
        (PRIMARY_SECRET, 403, r#"{"error":{"type":"authentication_error","message":"OAuth token has expired"}}"#.into()),
        ("post /v1/vault/credential/refresh |rejected|sk-primary-regression-secret|slot|anthropic#2", 200, credential(ALTERNATE_SECRET)),
        (ALTERNATE_SECRET, 200, r#"{"content":[{"text":"renewed"}]}"#.into()),
    ]).await;
    provider
        .set_model("claude-oauth@b:claude-sonnet-4-6")
        .unwrap();
    let events = provider
        .complete(&[], &[], "", None)
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    server.await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Ok(StreamEvent::TextDelta(t)) if t == "renewed"))
    );
    assert_eq!(provider.serving_account_key().as_deref(), Some("claude:b"));
}

#[tokio::test]
async fn byok_openai_explicit_api_identity_does_not_refresh_401() {
    let mut routing: serde_json::Value = serde_json::from_str(&openai_routing_response()).unwrap();
    routing["routing"]["failover_enabled"] = false.into();
    routing["routing"]["routes"][0]["account_key"] = "openai-api".into();
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, routing.to_string()),
        (
            "x-jcode-provider: openai\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            PRIMARY_SECRET,
            401,
            format!("invalid API key {PRIMARY_SECRET} {TEST_GRANT}"),
        ),
    ])
    .await;
    let error = provider.complete(&[], &[], "", None).await.err().unwrap();
    assert!(error.to_string().contains("401"));
    assert!(!error.to_string().contains("renewal"));
    assert!(!error.to_string().contains(PRIMARY_SECRET));
    assert!(!error.to_string().contains(TEST_GRANT));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_openai_second_401_does_not_refresh_again_or_leak_either_snapshot() {
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, openai_routing_response()),
        (
            "x-jcode-provider: openai\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (PRIMARY_SECRET, 401, "token expired".into()),
        (
            "post /v1/vault/credential/refresh |rejected|sk-primary-regression-secret|slot|openai",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            ALTERNATE_SECRET,
            401,
            format!("invalid {PRIMARY_SECRET} {ALTERNATE_SECRET} {TEST_GRANT}"),
        ),
    ])
    .await;
    provider
        .set_model("openai-oauth@a:gpt-future-native-2077")
        .unwrap();
    let error = provider.complete(&[], &[], "", None).await.err().unwrap();
    assert!(error.to_string().contains("401"));
    for secret in [PRIMARY_SECRET, ALTERNATE_SECRET, TEST_GRANT] {
        assert!(!error.to_string().contains(secret));
    }
    server.await.unwrap();
}
