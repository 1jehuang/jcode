use super::ProviderBlock::{self, *};

#[test]
fn provider_error_slots_survive_stream_http_and_hosted_wrapping() {
    for (message, expected) in [
        ("invalid_request (cyber_policy): rejected", CyberPolicy),
        (
            "Stream error: invalid_request_error (CYBER_POLICY): flagged",
            CyberPolicy,
        ),
        ("cyber_policy: rejected", CyberPolicy),
        ("Error: content_policy_violation: rejected", ContentPolicy),
        (
            "invalid_request_error (safety_violation): rejected",
            SafetyFilter,
        ),
        (
            "Azure OpenAI Responses stream error: invalid_request_error (content_filter): rejected",
            SafetyFilter,
        ),
        (
            r#"OpenAI API error 400 Bad Request: {"error":{"message":"private input","code":"cyber_policy"}}"#,
            CyberPolicy,
        ),
        (
            r#"HTTP 403: {"error":{"code":"content_filter"}}"#,
            SafetyFilter,
        ),
        (
            r#"{"error":{"type":"content_policy_violation","message":"timeout","code":"unsupported_value"}}"#,
            ContentPolicy,
        ),
        (
            r#"{"type":"response.failed","response":{"error":{"code":"content_policy_violation"}}}"#,
            ContentPolicy,
        ),
        (
            r#"Anthropic API error (400 Bad Request): {"error":{"type":"invalid_request_error","message":"Your request was blocked due to our usage policy."}}"#,
            ContentPolicy,
        ),
        (
            "Gemini blocked the prompt (PROHIBITED_CONTENT): Prompt violated policy",
            ContentPolicy,
        ),
        (
            "Antigravity stopped without content (SAFETY): Response blocked by safety filters",
            SafetyFilter,
        ),
        (
            "invalid_request_error: This content was flagged for possible cybersecurity risk.",
            CyberPolicy,
        ),
        (
            "turn failed (502 Bad Gateway): turn execution or persistence failed: invalid_request (cyber_policy): rejected",
            CyberPolicy,
        ),
        (
            "Stream error: turn failed (400 Bad Request): turn execution or persistence failed: The model provider rejected the input during content safety screening (HTTP 422). Review the message and included context against the provider's policy before sending again.",
            SafetyFilter,
        ),
        (
            "Provider guardrail stopped the response (stop_reason: refusal). The model declined to answer this request.",
            Refusal,
        ),
    ] {
        assert_eq!(
            ProviderBlock::from_error(message),
            Some(expected),
            "{message}"
        );
    }
}

#[test]
fn compatible_diagnostics_read_the_response_not_endpoint_model_or_hint() {
    let diagnostic = |status: &str, body: &str| {
        format!(
            "OpenAI-compatible chat request failed\n  endpoint: https://example.test/cyber_policy\n  model: content_filter\n  auth: key\n  status: {status}\n  response: {body}\nHint: the provider's content safety screening rejected the input."
        )
    };
    let blocked = r#"{"error":{"message":"input rejected by content safety screening"}}"#;
    assert_eq!(
        ProviderBlock::from_error(&diagnostic("422 Unprocessable Entity", blocked)),
        Some(SafetyFilter)
    );
    assert_eq!(
        ProviderBlock::from_error(&diagnostic("429 Too Many Requests", blocked)),
        None
    );
    assert_eq!(
        ProviderBlock::from_error(&diagnostic("400 Bad Request", "bad input")),
        None
    );
}

#[test]
fn unrelated_or_quoted_errors_and_stronger_receipts_stay_intact() {
    for message in [
        "",
        "invalid_request (cyber_policy_other): rejected",
        "error: unexpected content_filter setting",
        "tool error: invalid_request (cyber_policy): rejected",
        "permission denied by organization policy",
        "403 Forbidden: model not available for this account",
        "invalid_request_error: invalid input content type",
        "Stream error: connection refused",
        "Gemini returned no candidates for streamGenerateContent",
        "The model ended its turn without any visible output (stop_reason: end_turn). The provider returned an empty response; this is usually a transient upstream failure rather than a content filter. Retrying the request may help.",
        "turn failed (400 Bad Request): turn execution or persistence failed: Attachment too large. Try a smaller file.",
        "turn failed (502 Bad Gateway): turn execution or persistence failed: hosted turn not replayable: invalid_request (cyber_policy): rejected",
        "invalid_request (cyber_policy): hosted turn outcome unknown: tool",
        r#"{"error":{"code":"content_filter","message":"tool outcome unknown\u003a missing receipt"}}"#,
        r#"{"error":{"code":"other","message":"invalid_request (cyber_policy): rejected"}}"#,
        r#"{"error":{"code":"context_length_exceeded","message":"input rejected by content safety screening"}}"#,
        r#"{"error":{"message":"rejected"},"input":{"code":"cyber_policy"}}"#,
        r#"OpenAI API error 401 Unauthorized: {"error":{"code":"content_policy_violation"}}"#,
        r#"OpenAI API error 400 Bad Request: {"error":{"code":"content_filter"}"#,
    ] {
        assert_eq!(ProviderBlock::from_error(message), None, "{message}");
    }
}

#[test]
fn stop_metadata_must_not_hide_what_happened_to_the_turn() {
    assert_eq!(ProviderBlock::from_stop(Some("refusal"), ""), Some(Refusal));
    assert_eq!(
        ProviderBlock::from_stop(Some("end_turn"), "cyber_policy: blocked"),
        Some(CyberPolicy)
    );
    assert_eq!(ProviderBlock::from_stop(Some("end_turn"), ""), None);
    for message in [
        "hosted turn outcome unknown: tool",
        "hosted turn not replayable: content_filter",
        "hosted inference retries exhausted",
        "hosted turn explicitly cancelled",
    ] {
        assert_eq!(ProviderBlock::from_stop(Some("safety"), message), None);
    }
}

#[test]
fn only_explicit_reasons_describe_policy_stops_and_redacted_notices_round_trip() {
    for (reason, expected) in [
        (" REFUSAL ", Refusal),
        ("content_filter", SafetyFilter),
        ("SAFETY", SafetyFilter),
        ("model_guardrail", SafetyFilter),
        ("policy_violation_x", ContentPolicy),
        ("cyber_policy", CyberPolicy),
    ] {
        assert_eq!(ProviderBlock::from_stop_reason(reason), Some(expected));
        assert_eq!(
            ProviderBlock::from_detail(expected.detail()),
            Some(expected)
        );
        assert_eq!(ProviderBlock::from_error(expected.detail()), Some(expected));
    }
    for reason in [
        "end_turn",
        "max_tokens",
        "length",
        "stop",
        "unknown",
        "",
        "tool_use",
    ] {
        assert_eq!(ProviderBlock::from_stop_reason(reason), None, "{reason}");
    }
}
