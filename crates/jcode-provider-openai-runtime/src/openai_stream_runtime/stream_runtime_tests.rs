use super::*;

#[test]
fn service_tier_metadata_uses_serialized_request_not_later_preference() {
    let request = serde_json::json!({"service_tier": "priority"});
    let requested = request
        .get("service_tier")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut event = StreamEvent::ServiceTier {
        tier: "default".into(),
        requested: None,
    };
    bind_requested_service_tier(&mut event, &requested);
    assert!(
        matches!(event, StreamEvent::ServiceTier { requested: Some(ref tier), .. } if tier == "priority")
    );
    // An omitted request field must stay omitted, even if a preference has
    // changed to Ultrafast while the network request was in flight.
    bind_requested_service_tier(&mut event, &None);
    assert!(matches!(
        event,
        StreamEvent::ServiceTier {
            requested: None,
            ..
        }
    ));
}

#[test]
fn service_tier_headers_follow_serialized_tier_on_both_transports() {
    let client = Client::new();
    for mode in 0..3 {
        let oauth = mode != 0;
        let creds = CodexCredentials {
            access_token: "fixture-token".into(),
            refresh_token: if mode == 1 {
                "refresh".into()
            } else {
                String::new()
            },
            id_token: (mode == 2).then(|| "id-token".into()),
            account_id: Some("fixture-account".into()),
            expires_at: None,
        };
        for tier in [
            None,
            Some("default"),
            Some("auto"),
            Some("priority"),
            Some("fast"),
            Some("flex"),
            Some("ultrafast"),
        ] {
            let http = response_http_request(
                &client,
                "https://example.test/responses",
                &creds.access_token,
                oauth,
                None,
                None,
                Some("gpt-6.1-sol"),
                tier,
            )
            .json(&serde_json::json!({"service_tier": tier}))
            .build()
            .unwrap();
            let ws = openai_websocket_prewarm::websocket_request(
                &creds,
                &creds.access_token,
                None,
                Some("gpt-6.1-sol"),
                tier,
            )
            .unwrap();
            if !oauth {
                for header in [
                    "originator",
                    "chatgpt-account-id",
                    "session-id",
                    "x-codex-routing-hint",
                ] {
                    assert!(!http.headers().contains_key(header));
                    assert!(!ws.headers().contains_key(header));
                }
            }
            let expected = (!oauth && tier == Some("ultrafast")).then_some("ultrafast");
            let routing_hint = oauth.then(|| match tier {
                Some(tier) => format!("model=gpt-6.1-sol;tier={tier}"),
                None => "model=gpt-6.1-sol".to_string(),
            });
            assert_eq!(
                http.headers()
                    .get("x-codex-routing-hint")
                    .map(|v| v.to_str().unwrap()),
                routing_hint.as_deref()
            );
            assert_eq!(
                ws.headers()
                    .get("x-codex-routing-hint")
                    .map(|v| v.to_str().unwrap()),
                routing_hint.as_deref()
            );
            assert_eq!(
                http.headers()
                    .get("OpenAI-Service-Tier")
                    .map(|v| v.to_str().unwrap()),
                expected
            );
            assert_eq!(
                ws.headers()
                    .get("OpenAI-Service-Tier")
                    .map(|v| v.to_str().unwrap()),
                expected
            );
        }
    }
}

fn dummy_credentials() -> Arc<RwLock<CachedCredentials>> {
    Arc::new(RwLock::new(
        CodexCredentials {
            access_token: "at_old".into(),
            refresh_token: "rt_old".into(),
            id_token: None,
            account_id: Some("acct_dummy".into()),
            expires_at: Some(1),
        }
        .into(),
    ))
}

fn rotated_tokens() -> oauth::OAuthTokens {
    oauth::OAuthTokens {
        access_token: "at_new".into(),
        refresh_token: "rt_new".into(),
        expires_at: 42,
        id_token: None,
        scopes: Vec::new(),
    }
}

/// Issue #1757: once rotation has started, a cancelled caller must not
/// leave the consumed refresh token in memory.
#[tokio::test]
async fn refresh_commit_survives_caller_cancellation() {
    let _env = crate::openai_credentials::tests::TestEnv::new();
    let credentials = dummy_credentials();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let caller_credentials = Arc::clone(&credentials);
    let caller = tokio::spawn(async move {
        refresh_and_commit_openai_tokens(
            jcode_provider_core::CredentialMode::Auto,
            &caller_credentials,
            "rt_old",
            jcode_provider_core::AccountScope::Legacy,
            async move {
                started_tx.send(()).unwrap();
                release_rx.await.unwrap();
                Ok(rotated_tokens())
            },
        )
        .await
    });
    started_rx.await.unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    release_tx.send(()).unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        while credentials.read().await.refresh_token != "rt_new" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("rotated tokens must be committed in memory after caller cancellation");
    let creds = credentials.read().await;
    assert_eq!(creds.access_token, "at_new");
    assert_eq!(creds.account_id.as_deref(), Some("acct_dummy"));
    assert_eq!(creds.expires_at, Some(42));
}

#[tokio::test]
async fn refresh_failure_leaves_in_memory_credentials_untouched() {
    let _env = crate::openai_credentials::tests::TestEnv::new();
    let credentials = dummy_credentials();
    let err = refresh_and_commit_openai_tokens(
        jcode_provider_core::CredentialMode::Auto,
        &credentials,
        "rt_old",
        jcode_provider_core::AccountScope::Legacy,
        async {
            anyhow::bail!("OpenAI token refresh timed out after 30s waiting for response headers")
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("timed out"));
    let creds = credentials.read().await;
    assert_eq!(creds.access_token, "at_old");
    assert_eq!(creds.refresh_token, "rt_old");
}

#[test]
fn unauthorized_triggers_token_refresh() {
    assert!(should_refresh_token(StatusCode::UNAUTHORIZED, ""));
}

#[test]
fn forbidden_triggers_refresh_only_for_token_bodies() {
    assert!(should_refresh_token(
        StatusCode::FORBIDDEN,
        "access token expired"
    ));
    assert!(!should_refresh_token(
        StatusCode::FORBIDDEN,
        "region not allowed"
    ));
}

#[test]
fn refreshed_token_marker_is_retryable() {
    // After a 401/403 we force-refresh the OpenAI token and surface this
    // marker so the retry loop reconnects with the new credentials.
    assert!(is_retryable_error(
        "openai token refreshed, retrying: 401 unauthorized"
    ));
}

#[test]
fn missing_or_failed_refresh_is_not_retryable() {
    assert!(!is_retryable_error(
        "openai rejected the access token and no refresh token is available; run /login to re-authenticate: 401"
    ));
    assert!(!is_retryable_error(
        "openai token refresh failed; run /login to re-authenticate: network error"
    ));
}

#[test]
fn tls_transient_errors_are_retryable() {
    // Regression for issue #338: transient TLS faults must be retried on
    // the OpenAI path, matching every other provider. Callers pass the
    // error string already lowercased.
    assert!(is_retryable_error(
        "stream error: io error: received fatal alert: badrecordmac"
    ));
    assert!(is_retryable_error("received fatal alert: badrecordmac"));
    assert!(is_retryable_error("decryption failed or bad record mac"));
    assert!(is_retryable_error("tls handshake eof"));
    assert!(is_retryable_error("connection aborted"));
    assert!(is_retryable_error("temporary failure in name resolution"));
    assert!(is_retryable_error("no route to host"));
    assert!(is_retryable_error("network is unreachable"));
    // A send-level cause that callers now surface via the full anyhow
    // chain ({:#}) instead of the masked top-level context alone.
    assert!(is_retryable_error(
        "failed to send request to openai api: error sending request: received fatal alert: badrecordmac"
    ));
}

#[test]
fn rate_limit_is_retryable() {
    // Regression for issue #338 (gap #2): 429s should be retried, unifying
    // behavior with Anthropic/Copilot.
    assert!(is_retryable_error("429 too many requests"));
    assert!(is_retryable_error("rate limit exceeded"));
    assert!(is_retryable_error("rate_limit_exceeded"));
    assert!(!is_retryable_error("rate limited: usage_limit_reached"));
    assert!(!is_retryable_error(
        "openai api error 400: rate_limit is not a valid parameter"
    ));
    assert!(!is_retryable_error_with_hint(
        "rate limited: wait",
        Some(Duration::from_secs(60))
    ));
}

#[test]
fn terminal_cause_beats_model_denial_and_transport_fallback() {
    let reason =
        "tool outcome unknown: model unavailable, falling back from websockets to https transport";
    assert!(!is_retryable_error(reason));
    assert_eq!(
        classify_unavailable_model_error(StatusCode::FORBIDDEN, reason),
        None
    );
}

#[test]
fn auth_errors_remain_non_retryable() {
    assert!(!is_retryable_error("401 unauthorized"));
    assert!(!is_retryable_error("invalid api key"));
}
#[test]
fn cache_affinity_https_matches_websocket_session_header() {
    let client = Client::new();
    let mut credentials = CodexCredentials {
        access_token: "fixture-token".into(),
        refresh_token: "fixture-refresh".into(),
        id_token: None,
        account_id: Some("fixture-account".into()),
        expires_at: None,
    };
    for oauth in [true, false] {
        if !oauth {
            credentials.refresh_token.clear();
        }
        let http = response_http_request(
            &client,
            "https://example.test/responses",
            &credentials.access_token,
            oauth,
            credentials.account_id.as_deref(),
            Some("persisted-session"),
            None,
            None,
        )
        .json(&serde_json::json!({"prompt_cache_key":"persisted-session"}))
        .build()
        .unwrap();
        let ws = openai_websocket_prewarm::websocket_request(
            &credentials,
            &credentials.access_token,
            Some("persisted-session"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            http.headers().get("session-id"),
            ws.headers().get("session-id")
        );
        assert_eq!(http.headers().contains_key("session-id"), oauth);
        assert_eq!(
            http.headers().get("chatgpt-account-id"),
            ws.headers().get("chatgpt-account-id")
        );
        assert_eq!(http.headers()["authorization"], "Bearer fixture-token");
        if oauth {
            assert_eq!(http.headers()["session-id"], "persisted-session");
        }
    }
}

/// Regression (Getty, 2026-12-04): a transient "unable to verify model access
/// right now. please retry" error was recorded as model unavailability, so the
/// next turn silently swapped the selected gpt-6.2-sol for gpt-6-astra. It must
/// be retried on the same model and never recorded as a denial.
#[test]
fn transient_model_access_check_is_retried_not_recorded_as_unavailable() {
    let body = r#"{"error":{"message":"Unable to verify model access right now. Please retry. The model gpt-6.2-sol is temporarily unavailable."}}"#;
    for status in [
        StatusCode::FORBIDDEN,
        StatusCode::BAD_REQUEST,
        StatusCode::NOT_FOUND,
    ] {
        assert_eq!(classify_unavailable_model_error(status, body), None);
    }
    assert!(is_retryable_error(&body.to_ascii_lowercase()));

    let scope = "transient-model-access-regression";
    maybe_record_runtime_model_unavailable_from_stream_error(scope, "gpt-6.2-sol", body);
    assert_ne!(
        jcode_base::provider::model_availability_for_scope(scope, "gpt-6.2-sol").state,
        jcode_base::provider::AccountModelAvailabilityState::Unavailable
    );

    // A stale transient record from an older build must not force a fallback.
    jcode_base::provider::record_model_unavailable_for_scope(
        scope,
        "gpt-6.2-sol",
        "model denied by OpenAI API (status 403): unable to verify model access right now. please retry",
    );
    assert_ne!(
        jcode_base::provider::model_availability_for_scope(scope, "gpt-6.2-sol").state,
        jcode_base::provider::AccountModelAvailabilityState::Unavailable
    );

    // Definitive denials still count.
    assert!(
        classify_unavailable_model_error(
            StatusCode::FORBIDDEN,
            "Your account does not have access to model gpt-6.2-sol"
        )
        .is_some()
    );
}
