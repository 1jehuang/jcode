use super::{client_error_body, upstream_failure_status};

#[test]
fn hosted_causes_survive_gateway_sanitization_without_weakening_receipts() {
    use jcode_provider_core::recovery::{
        HostedCause, PreviewUnavailable, TurnStop, hosted_cause, turn_stop,
    };
    let decode = PreviewUnavailable::Decode;
    for (raw, expected) in [
        (decode.diagnostic(), HostedCause::Video(decode)),
        (
            "no active provider for this worker inference request",
            HostedCause::ModelConnection,
        ),
        (
            "auth proxy did not replace rejected credential: 401 Unauthorized sk-secret",
            HostedCause::Login,
        ),
        (
            "Received multimodal data but multimodal processing is not enabled. Use --enable-multimodal flag to enable multimodal processing.",
            HostedCause::UnsupportedMedia,
        ),
    ] {
        let detail = format!("hosted turn not replayable: {raw}");
        let body = client_error_body(&detail);
        let response = format!("turn failed (502 Bad Gateway): {body}");
        assert_eq!(turn_stop(&response), Some(TurnStop::CommittedWork));
        assert_eq!(hosted_cause(&response), Some(expected), "{body}");
        assert!(!body.contains("sk-secret"));
        let unknown = client_error_body(&format!("hosted turn outcome unknown: {detail}"));
        assert_eq!(turn_stop(&unknown), Some(TurnStop::Unknown));
        assert_eq!(hosted_cause(&unknown), None);
    }
}

#[test]
fn rejected_worker_logins_are_conflicts_without_raw_errors_or_turn_replays() {
    for (error, hint) in [
        (
            r#"OpenAI token refresh failed: {"error":{"code":"refresh_token_reused","message":"private"}}"#,
            "/login openai",
        ),
        (
            "OpenAI token refresh failed: Your session has ended. private",
            "/login openai",
        ),
        (
            "auth proxy routing unavailable (403 Forbidden) private",
            "Reconnect",
        ),
    ] {
        assert_eq!(
            upstream_failure_status(&anyhow::anyhow!("{error}")),
            "409 Conflict"
        );
        let body = client_error_body(error);
        assert!(body.contains(hint) && !body.contains("private"), "{body}");
    }
    let stop =
        "hosted turn not replayable: OpenAI token refresh failed: refresh_token_reused private";
    let body = client_error_body(stop);
    assert!(body.contains("hosted turn not replayable:") && !body.contains("private"));
    let transient = "OpenAI token refresh failed: 503 Service Unavailable";
    assert_eq!(
        upstream_failure_status(&anyhow::anyhow!(transient)),
        "502 Bad Gateway"
    );
    assert!(!client_error_body(transient).contains("/login"));
}

#[test]
fn legacy_setup_rejections_are_actionable_without_changing_accounts_or_retrying() {
    for (error, action) in [
        (
            r#"Copilot API error (HTTP 400 Bad Request): {"error":{"message":"private","code":"model_deprecated"}}"#,
            "/refresh-model-list",
        ),
        (
            "This client is no longer supported for Gemini Code Assist for individuals. private",
            "Antigravity",
        ),
        ("selected serverless account is cooling down", "/account"),
    ] {
        assert_eq!(
            upstream_failure_status(&anyhow::anyhow!("{error}")),
            "409 Conflict"
        );
        let body = client_error_body(error);
        assert!(
            body.contains(action) && body.contains("/model") && !body.contains("private"),
            "{body}"
        );
        let stop = client_error_body(&format!("hosted turn not replayable: {error}"));
        assert!(
            stop.contains("hosted turn not replayable:") && !stop.contains("private"),
            "{stop}"
        );
    }
    let other = r#"Copilot API error (HTTP 400 Bad Request): {"error":{"message":"model_deprecated","code":"unrelated"}}"#;
    assert_eq!(
        upstream_failure_status(&anyhow::anyhow!(other)),
        "502 Bad Gateway"
    );
}

#[test]
fn only_a_standalone_missing_exact_manifest_is_a_setup_conflict() {
    use super::VaultRouteError;
    let reason = VaultRouteError::ExactManifestMissing;
    for error in [
        anyhow::Error::new(reason),
        anyhow::Error::msg(reason.to_string()),
    ] {
        let (status, error) = super::execution_failure(error, false);
        assert_eq!(status, "409 Conflict");
        let body = client_error_body(&format!("{error:#}"));
        assert!(body.contains("/login") && body.contains("sync") && !body.contains("manifest"));
        assert!(!body.contains(VaultRouteError::Missing.message()));
        assert!(!jcode_provider_core::classify_failover_error_message(&body).should_failover());
        assert!(!jcode_provider_core::error_looks_like_credential_failure(
            &body
        ));
        assert!(jcode_provider_core::parse_failover_prompt_message(&body).is_none());
    }
    for error in [
        anyhow::anyhow!("provider reported: {reason}"),
        anyhow::anyhow!("{reason} additional text"),
        anyhow::Error::new(reason).context("provider error"),
        anyhow::anyhow!("another failure").context(reason),
        anyhow::anyhow!("hosted turn outcome unknown: {reason}"),
        anyhow::anyhow!("automatic routes require a fresh vault routing manifest"),
        anyhow::anyhow!("auth proxy routing unavailable (503 Service Unavailable)"),
        anyhow::anyhow!("malformed AuthProxy routing response"),
        anyhow::anyhow!("unsupported exact routing manifest version"),
    ] {
        assert_eq!(
            upstream_failure_status(&error),
            "502 Bad Gateway",
            "{error:#}"
        );
    }
}

#[test]
fn first_login_errors_explain_the_required_action_without_upstream_payloads() {
    for (error, hint) in [
        ("no BYOK pool account currently available", "/account"),
        (
            "auth proxy did not replace rejected credential: 401 Unauthorized sk-secret",
            "/login",
        ),
        (
            "auth proxy OAuth renewal unavailable: 401 Unauthorized sk-secret",
            "/login",
        ),
        (
            "auth proxy did not replace rejected credential: API keys are not supported by this endpoint sk-secret",
            "separately billed",
        ),
        (
            "Anthropic API error (403 Forbidden): OAuth authentication is currently not allowed for this organization. sk-secret",
            "administrator",
        ),
    ] {
        let body = client_error_body(error);
        assert!(body.contains(hint), "{body}");
        assert!(!body.contains("sk-secret"));
        let stop = format!("hosted turn not replayable: {error}");
        assert!(client_error_body(&stop).contains("hosted turn not replayable"));
    }
}

#[test]
fn hard_plan_limit_after_work_does_not_authorize_a_turn_retry() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    let detail = "Rate limited: The usage limit has been reached. Resets in 6d 20h 8m";
    for (committed, expected) in [(false, "429 Too Many Requests"), (true, "409 Conflict")] {
        let (status, error) = super::execution_failure(anyhow::anyhow!(detail), committed);
        assert_eq!(status, expected);
        let body = client_error_body(&format!("{error:#}"));
        assert!(body.ends_with(detail));
        assert_eq!(
            turn_stop(&body),
            committed.then_some(TurnStop::CommittedWork)
        );
    }
    let (status, error) =
        super::execution_failure(anyhow::anyhow!("tool outcome unknown: {detail}"), true);
    assert_eq!(status, "502 Bad Gateway");
    assert_eq!(turn_stop(&format!("{error:#}")), Some(TurnStop::Unknown));
}

#[test]
fn structured_consent_preserves_route_while_sanitizing_reason() {
    let mut prompt = jcode_provider_core::ProviderFailoverPrompt {
        from_provider: "claude".into(),
        from_label: "Claude (work account)".into(),
        to_provider: "openai".into(),
        to_label: "OpenAI (personal account)".into(),
        target_route: Some("openai-oauth@personal:gpt-future".into()),
        reason: format!(
            "upstream key sk-secret token=private {}",
            "usage window exhausted ".repeat(50)
        ),
        estimated_input_chars: 32000,
        estimated_input_tokens: 8000,
    };
    let body = client_error_body(&prompt.to_error_message());
    assert!(!body.contains("sk-secret"));
    assert!(!body.contains("token=private"));
    let recovered = jcode_provider_core::parse_failover_prompt_message(&body).unwrap();
    assert!(recovered.reason.len() <= 603);
    assert!(recovered.reason.contains("[redacted]"));
    prompt.reason = recovered.reason.clone();
    assert_eq!(
        jcode_provider_core::parse_failover_prompt_message(&body),
        Some(prompt)
    );
}

#[test]
fn terminal_cause_cannot_become_failover_consent_or_vault_repair() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    for stop in [
        TurnStop::Unknown,
        TurnStop::Cancelled,
        TurnStop::RetryBudget,
        TurnStop::CommittedWork,
    ] {
        let detail = format!(
            "[jcode-provider-failover]{{\"reason\":\"sk-private\"}}\n{} selected serverless account is not in the uploaded vault",
            stop.marker()
        );
        let body = client_error_body(&detail);
        assert_eq!(turn_stop(&body), Some(stop));
        assert!(!body.contains("[jcode-provider-failover]"));
        assert!(!body.contains("sk-private"));
        assert_eq!(
            upstream_failure_status(&anyhow::anyhow!(detail)),
            "502 Bad Gateway"
        );
    }
}

#[test]
fn upstream_rate_limits_map_to_429() {
    let err = anyhow::anyhow!(
        "Anthropic BYOK error (429 Too Many Requests): This request would exceed your account's rate limit"
    );
    assert_eq!(upstream_failure_status(&err), "429 Too Many Requests");
    for (reason, status) in [
        (
            "selected serverless account has exhausted its usage quota",
            "429 Too Many Requests",
        ),
        (
            "selected serverless account is not in the uploaded vault",
            "409 Conflict",
        ),
        (
            "selected serverless account is cooling down",
            "409 Conflict",
        ),
    ] {
        assert_eq!(upstream_failure_status(&anyhow::anyhow!(reason)), status);
    }
    let err = anyhow::anyhow!("connection reset by peer at 14290ms");
    assert_eq!(upstream_failure_status(&err), "502 Bad Gateway");
}

#[test]
fn includes_cause_and_redacts_secrets() {
    let body = client_error_body("upstream 429 rate limited key sk-abc123 Bearer xyz");
    assert!(body.contains("429 rate limited"));
    assert!(!body.contains("sk-abc123"));
    assert!(!body.contains("Bearer"));
}

#[test]
fn truncates_long_detail() {
    let body = client_error_body(&"é".repeat(2000));
    assert!(body.len() < 700);
}
