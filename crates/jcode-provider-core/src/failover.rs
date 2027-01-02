use serde::{Deserialize, Serialize};

const PROVIDER_FAILOVER_PROMPT_PREFIX: &str = "[jcode-provider-failover]";

/// Preflight result shared across the worker's string-only inference boundary.
pub const MISSING_PROVIDER: &str = "No model provider configured for this request. Use `/login` to connect a provider or `/model` to select a configured model.";

/// Shared permission gate for automatic account/model switches. Explicit user
/// selections do not use this gate. Eligibility must be recomputed immediately
/// before applying a switch, not trusted from an earlier offer or countdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutomaticFailoverEligibility {
    pub automatic_consent: bool,
    pub source_pool_member: bool,
    pub target_pool_approved: bool,
}

impl AutomaticFailoverEligibility {
    pub fn denial_reason(self) -> Option<&'static str> {
        if !self.automatic_consent {
            Some("countdown auto-switch is disabled")
        } else if !self.source_pool_member {
            Some("source account is not in the auto-switch group")
        } else if !self.target_pool_approved {
            Some("target account is not eligible in the auto-switch group")
        } else {
            None
        }
    }

    pub fn allowed(self) -> bool {
        self.denial_reason().is_none()
    }
}

#[cfg(test)]
mod automatic_eligibility_tests {
    use super::AutomaticFailoverEligibility;

    #[test]
    fn every_permission_is_required_and_can_be_revoked() {
        for automatic_consent in [false, true] {
            for source_pool_member in [false, true] {
                for target_pool_approved in [false, true] {
                    let gate = AutomaticFailoverEligibility {
                        automatic_consent,
                        source_pool_member,
                        target_pool_approved,
                    };
                    assert_eq!(
                        gate.allowed(),
                        automatic_consent && source_pool_member && target_pool_approved
                    );
                    assert_eq!(gate.denial_reason().is_none(), gate.allowed());
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderFailoverPrompt {
    pub from_provider: String,
    pub from_label: String,
    pub to_provider: String,
    pub to_label: String,
    /// Exact pool-approved model request. Old prompts without a route require manual consent.
    #[serde(default)]
    pub target_route: Option<String>,
    pub reason: String,
    pub estimated_input_chars: usize,
    pub estimated_input_tokens: usize,
}

impl ProviderFailoverPrompt {
    pub fn to_error_message(&self) -> String {
        let payload = serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string());
        format!(
            "{PROVIDER_FAILOVER_PROMPT_PREFIX}{payload}\n{} is unavailable; switching to {} would resend about {} input tokens (~{} chars).",
            self.from_label, self.to_label, self.estimated_input_tokens, self.estimated_input_chars,
        )
    }
}

pub fn parse_failover_prompt_message(message: &str) -> Option<ProviderFailoverPrompt> {
    let line = message.lines().next()?.trim();
    let json = line.strip_prefix(PROVIDER_FAILOVER_PROMPT_PREFIX)?;
    let prompt: ProviderFailoverPrompt = serde_json::from_str(json).ok()?;
    // Check both the entire error chain and the decoded JSON reason. A
    // provider-switch offer would resend the original input.
    (crate::recovery::turn_stop(message).is_none()
        && crate::recovery::turn_stop(&prompt.reason).is_none())
    .then_some(prompt)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailoverDecision {
    None,
    RetryNextProvider,
    /// A different enrolled login may serve this model. The rejected login
    /// is still usable for other models and must not acquire a cooldown.
    RetryAlternateAccount,
    RetryAndMarkUnavailable,
}

impl FailoverDecision {
    pub fn should_failover(self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn should_mark_provider_unavailable(self) -> bool {
        matches!(self, Self::RetryAndMarkUnavailable)
    }

    pub fn should_try_another_account(self) -> bool {
        matches!(
            self,
            Self::RetryAlternateAccount | Self::RetryAndMarkUnavailable
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::RetryNextProvider => "retry-next-provider",
            Self::RetryAlternateAccount => "retry-alternate-account",
            Self::RetryAndMarkUnavailable => "retry-and-mark-unavailable",
        }
    }
}

fn contains_independent_status_code(haystack: &str, code: &str) -> bool {
    let haystack_bytes = haystack.as_bytes();
    let code_len = code.len();

    haystack.match_indices(code).any(|(start, _)| {
        let before_ok = start == 0 || !haystack_bytes[start - 1].is_ascii_digit();
        let end = start + code_len;
        let after_ok = end == haystack_bytes.len() || !haystack_bytes[end].is_ascii_digit();
        before_ok && after_ok
    })
}

/// Only explicit plan/window or balance exhaustion bypasses the TUI countdown.
/// HTTP 429, rate limits, billing errors and generic quota errors are ambiguous.
pub fn is_definitive_usage_exhaustion(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    if crate::recovery::turn_stop_lowercase(&lower).is_some() {
        return false;
    }
    definitive_usage_exhaustion(&lower)
}

fn definitive_usage_exhaustion(lower: &str) -> bool {
    [
        "usage_limit_reached",
        "usage limit reached",
        "usage limit has been reached",
        "you have reached your usage limit",
        "you have reached your weekly limit",
        "usage exhausted",
        "selected serverless account has exhausted its usage quota",
        "quota exhausted",
        "quota has been exhausted",
        "quota_exhausted",
        "individual quota reached",
        "credits have run out",
        "credit balance is too low",
        "insufficient_quota",
        "insufficient credit",
        "weekly limit reached",
        "weekly limit has been reached",
        "weekly usage limit reached",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub fn classify_failover_error_message(message: &str) -> FailoverDecision {
    let lower = message.to_ascii_lowercase();
    if crate::recovery::turn_stop_lowercase(&lower).is_some() {
        return FailoverDecision::None;
    }

    let request_size_or_context = [
        "context length",
        "context_length",
        "context window",
        "maximum context",
        "prompt is too long",
        "input is too long",
        "too many tokens",
        "max tokens",
        "token limit",
        "token_limit",
        "413 payload too large",
        "413 request entity too large",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || contains_independent_status_code(&lower, "413");
    if request_size_or_context {
        return FailoverDecision::RetryNextProvider;
    }

    let rate_or_quota = definitive_usage_exhaustion(&lower)
        || [
            "rate limit",
            "rate-limited",
            "too many requests",
            "quota",
            "credit balance",
            "credits have run out",
            "insufficient credit",
            "billing",
            "payment required",
            "usage tier",
            // Plan/usage-window exhaustion, e.g. OpenAI OAuth `usage_limit_reached`.
            "usage_limit",
            "usage limit",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        || contains_independent_status_code(&lower, "429")
        || contains_independent_status_code(&lower, "402");
    if rate_or_quota {
        return FailoverDecision::RetryAndMarkUnavailable;
    }

    // After same-model retries, a temporary verification failure can still
    // carry HTTP 403 Forbidden. Do not cool down or switch the selected route.
    let forbidden = (lower.contains("forbidden")
        || contains_independent_status_code(&lower, "403"))
        && !jcode_tool_types::recovery::model_access_check_failed_lowercase(&lower);

    let auth_or_access = [
        // Some backends omit HTTP status codes for disabled accounts.
        "account_deactivated",
        "account_disabled",
        "account_banned",
        "account_suspended",
        "account has been deactivated",
        "account has been disabled",
        "account has been banned",
        "account has been suspended",
        "account is deactivated",
        "account is disabled",
        "account is banned",
        "account is suspended",
        "account suspended",
        "account banned",
        "organization has been disabled",
        "not accessible by integration",
        "provider unavailable",
        "provider not available",
        "provider is unavailable",
        "provider currently unavailable",
        "provider not configured",
        "credentials are not configured",
        "no credentials",
        "token exchange failed",
        // Cached permanent refresh rejection no longer carries the original
        // OAuth error code or HTTP status, but still needs account failover.
        "refresh token was previously rejected",
        "authentication failed",
        "unauthorized",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || crate::transport::has_rejected_oauth_grant(&lower)
        || contains_independent_status_code(&lower, "401");
    if auth_or_access {
        return FailoverDecision::RetryAndMarkUnavailable;
    }

    // A 403 can deny just one model, not the login or its plan quota. Use
    // explicit model-specific language, not any mention of a model in the
    // request. Credential and suspension signals above always take priority.
    if forbidden
        && !crate::transport::should_refresh_oauth(403, &lower)
        && !crate::fallback_pick::error_looks_like_credential_failure(&lower)
        && [
            "does not have access to this model",
            "does not have access to model",
            "do not have access to this model",
            "do not have access to model",
            "model access denied",
            "access denied for model",
            "model_not_in_account",
            "model_not_in_accessible_catalog",
            "model_not_found",
            "model_access_denied",
            "not supported when using codex with a chatgpt account",
        ]
        .iter()
        .any(|phrase| lower.contains(phrase))
    {
        return FailoverDecision::RetryAlternateAccount;
    }
    if forbidden || lower.contains("access denied") {
        return FailoverDecision::RetryAndMarkUnavailable;
    }

    FailoverDecision::None
}

fn is_request_metadata(line: &str) -> bool {
    ["endpoint:", "model:", "auth:"]
        .iter()
        .any(|prefix| line.trim_start().starts_with(prefix))
}

/// Parse a formatted status, a relayed HTTP status, or a leading status code.
/// Request metadata and codes embedded in identifiers or longer numbers are ignored.
pub fn parse_http_status_message(message: &str) -> Option<u16> {
    let lower = message.to_ascii_lowercase();
    for line in lower.lines().filter(|line| !is_request_metadata(line)) {
        let line = line.trim_start();
        let tail = ["status:", "http ", "anthropic api error ("]
            .iter()
            .find_map(|marker| {
                line.match_indices(marker).find_map(|(idx, _)| {
                    let boundary = idx == 0
                        || !line.as_bytes()[idx - 1].is_ascii_alphanumeric()
                            && line.as_bytes()[idx - 1] != b'_';
                    boundary.then_some(&line[idx + marker.len()..])
                })
            })
            .unwrap_or(line)
            .trim_start();
        let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 3
            && !tail
                .as_bytes()
                .get(digits)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            && let Ok(status) = tail[..digits].parse::<u16>()
            && (100..600).contains(&status)
        {
            return Some(status);
        }
    }
    None
}

/// Whether a failed request means the provider is temporarily overloaded on
/// its side: HTTP 5xx (including the non-standard 529 "overloaded"), or the
/// wording providers use for a busy period ("heavy usage", "try again in a
/// moment"). The provider answered, so this is not a network problem, but
/// waiting and resending the same turn usually works.
///
/// Permanent failures are never an overload, even when their body happens
/// to use overload wording (a 404 model-not-found saying "temporarily
/// unavailable"): the statuses the provider runtime refuses to retry
/// (400, 401, 402, 403, 404, 405, 406, 422) are rejected before the wording
/// is checked.
pub fn is_provider_overload_message(message: &str) -> bool {
    let status = parse_http_status_message(message);
    if matches!(status, Some(400 | 401 | 402 | 403 | 404 | 405 | 406 | 422)) {
        return false;
    }
    let lower = message.to_ascii_lowercase();
    status.is_some_and(|code| (500..=599).contains(&code))
        || [
            "overloaded",
            "internal server error",
            "server_error",
            "service_unavailable",
            "heavy usage",
            "temporarily unavailable",
            "temporary unavailability",
            "try again in a moment",
            "server is busy",
            "at capacity",
            "capacity constraints",
            "503 service unavailable",
            "502 bad gateway",
            "504 gateway timeout",
            // A provider mid-deploy ("We're deploying an update right now
            // ... Please try again shortly.", "code":"DEPLOYING").
            "deploying",
            "try again shortly",
            // The provider lost its own upstream mid-response ("The model
            // provider's stream was interrupted. Please retry.").
            "stream was interrupted",
            // Chinese-language gateways: "服务暂时不可用" ("service temporarily
            // unavailable ... please retry later").
            "服务暂时不可用",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_model_access_check_does_not_rotate_or_cool_down_the_account() {
        for message in [
            r#"OpenAI API error 403 Forbidden: {"error":{"message":"Unable to verify model access right now. Please retry."}}"#,
            "turn failed: HTTP 403: Could not verify model access. Try again later.",
        ] {
            assert_eq!(
                classify_failover_error_message(message),
                FailoverDecision::None
            );
        }
        for message in [
            "403 Forbidden: unable to verify credentials, please retry",
            "401 Unauthorized: could not verify model access",
            "403 Forbidden: account suspended, unable to verify model access",
            "429 Too Many Requests: unable to verify model access",
        ] {
            assert_eq!(
                classify_failover_error_message(message),
                FailoverDecision::RetryAndMarkUnavailable
            );
        }
    }

    #[test]
    fn denied_model_can_rotate_but_cannot_cool_the_login() {
        for detail in [
            "Your account does not have access to this model",
            "Your account does not have access to model gpt-future-2077",
            "model access denied",
            r#"{"error":{"code":"model_not_found"}}"#,
        ] {
            let message = format!("OpenAI API error 403 Forbidden: {detail}");
            let decision = classify_failover_error_message(&message);
            assert!(decision.should_try_another_account(), "{detail}");
            assert!(!decision.should_mark_provider_unavailable(), "{detail}");
            for cause in [
                "account suspended",
                "invalid_token",
                "401 unauthorized",
                "quota exhausted",
            ] {
                assert!(
                    classify_failover_error_message(&format!("{message}: {cause}"))
                        .should_mark_provider_unavailable()
                );
            }
            assert!(
                !classify_failover_error_message(&format!("hosted turn not replayable: {message}"))
                    .should_failover()
            );
        }
        assert!(
            !classify_failover_error_message("413 context length exceeded")
                .should_try_another_account()
        );
        assert!(
            classify_failover_error_message("403 Forbidden: account disabled for model requests")
                .should_mark_provider_unavailable()
        );
    }

    #[test]
    fn disabled_accounts_trigger_rotation_without_http_status() {
        for message in [
            "account_deactivated: contact support",
            "Your account has been banned",
            "Your account is suspended",
            "account_disabled",
            "account_suspended",
            "account banned",
            "Your organization has been disabled",
        ] {
            assert_eq!(
                classify_failover_error_message(message),
                FailoverDecision::RetryAndMarkUnavailable,
                "{message}"
            );
        }
        for message in [
            "content blocked by safety policy",
            "tool execution disabled",
        ] {
            assert_eq!(
                classify_failover_error_message(message),
                FailoverDecision::None
            );
        }
    }

    #[test]
    fn definitive_exhaustion_excludes_ambiguous_rate_limits() {
        for message in [
            "hosted turn not replayable: selected serverless account has exhausted its usage quota",
            "hosted turn outcome unknown: selected serverless account has exhausted its usage quota",
            "429 rate_limit_error: This request would exceed your account's rate limit. Please try again later.",
            "429 Too Many Requests",
            "quota exceeded",
            "billing error",
            "usage tier limit",
            "rate limit exceeded; retry in 60 seconds",
        ] {
            assert!(!is_definitive_usage_exhaustion(message), "{message}");
        }
        for message in [
            "turn failed (429 Too Many Requests): turn execution or persistence failed: selected serverless account has exhausted its usage quota (retry_after_secs=60)",
            "usage_limit_reached: The usage limit has been reached",
            "You have reached your usage limit",
            "You have reached your weekly limit",
            "OAuth usage exhausted",
            "429 quota exhausted",
            "Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 2h16m14s.",
            "\"reason\": \"QUOTA_EXHAUSTED\"",
            "credits have run out",
            "insufficient_quota",
            "Your credit balance is too low",
        ] {
            assert!(is_definitive_usage_exhaustion(message), "{message}");
        }
    }

    #[test]
    fn shared_http_status_accepts_formatted_and_relayed_codes() {
        for (message, expected) in [
            ("  STATUS:529 upstream busy", 529),
            ("proxy relayed HTTP 529: upstream busy", 529),
            ("HTTP 401: temporarily unavailable", 401),
            ("429 Too Many Requests", 429),
            ("status: 100 Continue", 100),
            ("status: 599 upstream failed", 599),
            (
                "Anthropic API error (500 Internal Server Error): Internal server error",
                500,
            ),
            (
                "Anthropic API error (401 Unauthorized): Internal server error",
                401,
            ),
        ] {
            assert_eq!(
                parse_http_status_message(message),
                Some(expected),
                "{message}"
            );
        }
    }

    #[test]
    fn shared_http_status_ignores_metadata_before_real_status() {
        let message = "endpoint: HTTP 529\n MODEL: status: 503\n auth: HTTP 402\n status: 401 temporarily unavailable";
        assert_eq!(parse_http_status_message(message), Some(401));
    }

    #[test]
    fn shared_http_status_rejects_metadata_and_embedded_codes() {
        for message in [
            "",
            "no status here",
            "endpoint: HTTP 529",
            "model: status: 503",
            "auth: HTTP 401",
            "model529 failed",
            "status: 5290",
            "HTTP 529busy",
            "status: 529_id",
            "mystatus: 529",
            "model_http 529",
            "status: 099",
            "status: 600",
            "status: 99",
            "status: nope",
            "endpoint: http://localhost:529",
            "Anthropic API error (5000 Internal Server Error): failure",
            "Anthropic API error (500busy): failure",
            "endpoint: Anthropic API error (500 Internal Server Error)",
        ] {
            assert_eq!(parse_http_status_message(message), None, "{message}");
        }
    }

    #[test]
    fn anthropic_runtime_status_drives_overload_classification() {
        assert!(is_provider_overload_message(
            "Anthropic API error (500 Internal Server Error): {\"error\":{\"message\":\"Internal server error\"}}"
        ));
        assert!(!is_provider_overload_message(
            "Anthropic API error (401 Unauthorized): temporarily unavailable"
        ));
    }

    #[test]
    fn chinese_gateway_unavailable_is_overload() {
        assert!(is_provider_overload_message(
            "服务暂时不可用。 原因：上游服务、网络链路或代理返回异常响应。 解决方案：请稍后重试。"
        ));
    }

    #[test]
    fn failover_prompt_roundtrips_from_error_message() {
        let prompt = ProviderFailoverPrompt {
            from_provider: "claude".to_string(),
            from_label: "Anthropic".to_string(),
            to_provider: "openai".to_string(),
            to_label: "OpenAI".to_string(),
            target_route: Some("openai-oauth@work:gpt-5.4".into()),
            reason: "rate limit".to_string(),
            estimated_input_chars: 1200,
            estimated_input_tokens: 300,
        };

        let parsed = parse_failover_prompt_message(&prompt.to_error_message()).expect("prompt");
        assert_eq!(parsed, prompt);
    }

    #[test]
    fn legacy_prompt_without_target_route_requires_manual_selection() {
        let wire = r#"[jcode-provider-failover]{"from_provider":"claude","from_label":"Anthropic","to_provider":"openai","to_label":"OpenAI","reason":"rate limit","estimated_input_chars":1200,"estimated_input_tokens":300}"#;
        let prompt = parse_failover_prompt_message(wire).expect("legacy prompt");
        assert_eq!(prompt.target_route, None);
    }

    #[test]
    fn classifier_marks_rate_limits_unavailable() {
        assert_eq!(
            classify_failover_error_message("429 Too Many Requests"),
            FailoverDecision::RetryAndMarkUnavailable
        );
    }

    #[test]
    fn classifier_marks_usage_limit_unavailable() {
        assert_eq!(
            classify_failover_error_message(
                "usage_limit_reached: The usage limit has been reached"
            ),
            FailoverDecision::RetryAndMarkUnavailable
        );
    }

    #[test]
    fn classifier_marks_cached_refresh_rejection_unavailable() {
        for message in [
            "Claude OAuth refresh token was previously rejected by Anthropic and cannot be refreshed. Run `jcode login --provider claude` to mint a fresh token.",
            "claude refresh token was previously rejected by the provider and cannot be refreshed. Run `jcode login`.",
            "Failed to load credentials: REFRESH TOKEN WAS PREVIOUSLY REJECTED by the provider",
            "OpenAI token refresh failed: refresh_token_reused",
        ] {
            assert_eq!(
                classify_failover_error_message(message),
                FailoverDecision::RetryAndMarkUnavailable,
                "cached permanent refresh rejection must permit account failover: {message}",
            );
        }
        // Generic refresh failures are not evidence of invalid credentials.
        for message in [
            "Claude token refresh failed: 503 Service Unavailable",
            "Claude token refresh failed: connection reset by peer",
            "Claude token refresh failed: request timed out",
        ] {
            assert_eq!(
                classify_failover_error_message(message),
                FailoverDecision::None,
                "transient refresh failure must not poison an account: {message}",
            );
        }
    }

    #[test]
    fn classifier_retries_context_errors_without_marking_unavailable() {
        assert_eq!(
            classify_failover_error_message("context length exceeded"),
            FailoverDecision::RetryNextProvider
        );
    }

    #[test]
    fn classifier_ignores_embedded_status_digits() {
        assert_eq!(
            classify_failover_error_message("model version 4130 failed"),
            FailoverDecision::None
        );
    }
}
