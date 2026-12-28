//! Verify the selected route, not whichever local login a bare model resolves to.
use crate::provider::{ModelRoute, RouteSelection};

pub(super) fn remote_selection(
    model: &str,
    method: Option<&str>,
    routes: &[ModelRoute],
) -> Option<RouteSelection> {
    let method = method?;
    use jcode_provider_core::ModelRouteApiMethod;
    let identity = ModelRouteApiMethod::parse(method);
    if matches!(
        identity,
        ModelRouteApiMethod::Current
            | ModelRouteApiMethod::RemoteCatalog
            | ModelRouteApiMethod::Other(_)
    ) {
        return None;
    }
    let label = jcode_provider_core::oauth_account_label(method);
    let mut matching = routes.iter().filter(|route| {
        route.available
            && route.model == model
            && route.api_method_kind() == identity
            && jcode_provider_core::oauth_account_label(&route.api_method) == label
    });
    let route = matching.next()?;
    // Multiple profiles can expose the same name. Don't guess on a validation ping.
    matching
        .next()
        .is_none()
        .then(|| RouteSelection::from_model_route(route))
}

const PLAN: &str = "model not included with this ChatGPT login";
const QUOTA: &str = "usage allowance exhausted";
const RETIRED: &str = "Google no longer supports this Code Assist login";
const ORG: &str = "organization blocks OAuth sign-in";

pub(super) fn action(detail: &str) -> Option<&'static str> {
    match detail {
        PLAN => Some("Use /model to choose a model included with this login."),
        QUOTA => Some("Check /account for a reset or choose another account with /model."),
        RETIRED => Some("Use /login antigravity or select another provider with /model."),
        ORG => Some("Ask your administrator about OAuth or select another login with /model."),
        _ => None,
    }
}

/// Never copy a raw upstream error, which can include a key or account ID,
/// into a new user's readiness summary.
pub(super) fn detail(err: &anyhow::Error) -> String {
    let lower = format!("{err:#}").to_ascii_lowercase();
    let reason = if jcode_provider_core::is_definitive_usage_exhaustion(&lower) {
        QUOTA
    } else if lower.contains("not supported when using codex with a chatgpt account")
        || lower.contains("model_not_in_accessible_catalog")
        || lower.contains("model_not_in_account")
        || lower.contains("model isn't available on your chatgpt account")
    {
        PLAN
    } else if lower.contains("this client is no longer supported for gemini code assist")
        || lower.contains("google no longer serves gemini code assist for individuals")
    {
        RETIRED
    } else if lower.contains("oauth authentication is currently not allowed") {
        ORG
    } else if crate::auth::refresh_state::error_is_permanent_rejection(&lower)
        || [
            "401",
            "unauthorized",
            "invalid authentication",
            "invalid api key",
            "invalid_api_key",
            "invalid x-api-key",
            "api key not valid",
        ]
        .iter()
        .any(|s| lower.contains(s))
    {
        "login expired or invalid"
    } else if lower.contains("timed out") || lower.contains("timeout") {
        "timed out"
    } else if lower.contains("429") || lower.contains("rate limit") {
        "rate limited"
    } else if lower.contains("empty response") {
        "no response"
    } else {
        "could not verify this model"
    };
    reason.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onboarding_probe_never_substitutes_a_local_provider_or_metered_key() {
        let routes =
            ["openai-api-key", "openai-oauth@home", "openai-oauth@work"].map(|method| ModelRoute {
                model: "gpt-future".into(),
                api_method: method.into(),
                provider: "OpenAI".into(),
                available: true,
                cheapness: None,
                usage: None,
                detail: String::new(),
            });
        for method in [None, Some("openai-oauth"), Some("openai-oauth@gone")] {
            assert!(remote_selection("gpt-future", method, &routes).is_none());
        }
        let exact = remote_selection("gpt-future", Some("openai-oauth@work"), &routes).unwrap();
        assert_eq!(exact.routed_model_spec(), "openai-oauth@work:gpt-future");
        assert!(remote_selection("unknown", Some("openai-api"), &routes).is_none());
        let api = remote_selection("gpt-future", Some("openai-api"), &routes).unwrap();
        assert_eq!(api.routed_model_spec(), "openai-api:gpt-future");
    }

    #[test]
    fn onboarding_plan_denial_and_quota_are_not_login_failures() {
        for (msg, expected) in [
            (
                "OpenAI API error 400: model_not_in_accessible_catalog",
                PLAN,
            ),
            (
                "429 Too Many Requests: The usage limit has been reached",
                QUOTA,
            ),
            (
                "This client is no longer supported for Gemini Code Assist for individuals",
                RETIRED,
            ),
            (
                "OAuth authentication is currently not allowed for this organization",
                ORG,
            ),
        ] {
            let reason = detail(&anyhow::anyhow!("{msg} sk-private"));
            assert_eq!(reason, expected);
            assert!(action(&reason).unwrap().contains("/model"));
        }
        assert_eq!(
            detail(&anyhow::anyhow!("429 Too Many Requests")),
            "rate limited"
        );
        assert_eq!(
            detail(&anyhow::anyhow!("HTTP 401: invalid_api_key")),
            "login expired or invalid"
        );
        for message in [
            "refresh_token_reused",
            "openai refresh token was previously rejected",
        ] {
            assert_eq!(
                detail(&anyhow::anyhow!("{message} private")),
                "login expired or invalid"
            );
        }
        assert!(!detail(&anyhow::anyhow!("unrecognized sk-private")).contains("sk-private"));
    }
}
