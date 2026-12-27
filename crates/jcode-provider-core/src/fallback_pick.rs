//! Pick the "next best" model route to fall back to after a provider error.
//!
//! When the active model/route fails (auth error, rate limit, provider outage,
//! a broken API key while an OAuth login still works, ...), the UI offers the
//! user a one-keypress switch to a usable alternative and resends the turn. This
//! module is the single, pure source of truth for *which* alternative to offer.
//!
//! It is intentionally provider-agnostic and side-effect free so it can be unit
//! tested exhaustively and reused by both the local and remote TUI paths.

use crate::{ModelRoute, ModelRouteApiMethod, model_route_provider_labels_match};

/// Whether an api_method authenticates via an OAuth / subscription login rather
/// than a metered API key. Subscription logins are preferred as fallbacks: they
/// are the most likely path to "just work" when an API key is broken/unfunded,
/// and they bill against a flat subscription instead of per-token cost.
fn api_method_is_oauth(api_method: &ModelRouteApiMethod) -> bool {
    matches!(
        api_method,
        ModelRouteApiMethod::ClaudeOAuth
            | ModelRouteApiMethod::OpenAIOAuth
            | ModelRouteApiMethod::CodeAssistOAuth
            | ModelRouteApiMethod::Antigravity
            | ModelRouteApiMethod::GrokBuild
    )
}

/// Lower is better. Insert a discovered flagship immediately ahead of the
/// first older release in its family, even when both are bundled. Preserve
/// curated profile preferences on ties and the order of specialist models.
pub fn model_generation_rank(model: &str) -> usize {
    use crate::model_routing_policy::normalize_model_for_preference;
    let normalized = normalize_model_for_preference(model);
    let (catalog, prefix) = if normalized.starts_with("claude-") {
        (crate::ALL_CLAUDE_MODELS, "claude-opus-")
    } else {
        (crate::ALL_OPENAI_MODELS, "gpt-")
    };
    let position = catalog.iter().position(|id| {
        crate::model_id::strip_date_suffix(crate::model_id::strip_long_context_suffix(id))
            == normalized
    });
    let release = |id: &str| {
        if prefix == "gpt-" {
            frontier_gpt_version(id)
        } else {
            let version = id.strip_prefix(prefix)?;
            let (major, minor) = version.split_once('-').unwrap_or((version, "0"));
            match (major.parse(), minor.parse()) {
                (Ok(major), Ok(minor)) => bounded_version(major, minor),
                // Non-numeric variants retain their curated catalog rank.
                _ => None,
            }
        }
    };
    // Each catalog position has space for all bounded major/minor pairs.
    // Compare numbers only within the same family, never by catalog spelling.
    const STRIDE: usize = 1_000_000;
    if let Some(version) = release(&normalized) {
        let older = catalog
            .iter()
            .position(|id| release(id).is_some_and(|v| v < version));
        if let Some(slot) = position.into_iter().chain(older).min() {
            return slot * STRIDE + (STRIDE - 1 - (version.0 * 1000 + version.1));
        }
    }
    // Known GPT specialists remain ordered fallback choices, but not ahead
    // of a general release simply because their curated entry is higher.
    position.map_or(usize::MAX, |i| {
        let slot = if prefix == "gpt-" {
            catalog.len() + i
        } else {
            i
        };
        slot * STRIDE + STRIDE - 1
    })
}

fn bounded_version(major: u64, minor: u64) -> Option<(usize, usize)> {
    (major < 1000 && minor < 1000).then_some((major as usize, minor as usize))
}

fn frontier_gpt_version(model: &str) -> Option<(usize, usize)> {
    let version = crate::model_routing_policy::parse_gpt_frontier_version(model)?;
    match *version.as_slice() {
        [major] => bounded_version(major, 0),
        [major, minor] => bounded_version(major, minor),
        _ => None,
    }
}

fn models_match(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

fn api_methods_match(a: &str, a_provider: &str, b: &str, b_provider: &str) -> bool {
    ModelRouteApiMethod::parse_for_provider(a, a_provider)
        == ModelRouteApiMethod::parse_for_provider(b, b_provider)
}

/// Extra context about the failure that triggered the fallback search.
#[derive(Debug, Clone, Copy, Default)]
pub struct FallbackPickOptions {
    /// The failure was a credential/auth failure (expired OAuth session,
    /// invalid API key, failed token refresh, ...). Every route that uses the
    /// same credential is equally broken, so:
    /// - when the failed api_method is known, all same-provider routes with
    ///   that method are excluded (not just the same model), and
    /// - when the failed api_method is unknown, all same-provider routes are
    ///   excluded because any of them could share the broken credential.
    pub credential_failure: bool,
}

/// Whether `error` looks like a credential/auth failure for the active route's
/// provider account (expired or revoked OAuth session, failed token refresh,
/// invalid API key). Used to widen the fallback exclusion set: a broken
/// credential breaks every model behind it, so offering a sibling model on the
/// same credential would fail identically.
pub fn error_looks_like_credential_failure(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    if crate::recovery::turn_stop_lowercase(&lower).is_some() {
        return false;
    }
    let markers = [
        "token refresh failed",
        "refresh token was previously rejected",
        "re-authenticate",
        "session has ended",
        "authentication_error",
        "invalid x-api-key",
        "invalid api key",
        "incorrect api key",
        "api key not valid",
        "token expired",
        "unauthorized",
        "oauth token expired",
        "no refresh token",
        "credentials have been revoked",
        "please log in again",
        "run /login",
        "run `/login",
        "api key not found",
        "login expired",
        "selected serverless account is unavailable",
        "selected serverless account is not in the uploaded vault",
        "selected serverless account is cooling down",
    ];
    crate::transport::has_rejected_oauth_grant(&lower)
        || markers.iter().any(|marker| lower.contains(marker))
}

/// Pick the index of the best alternative route to fall back to, given the
/// currently-selected route that just failed.
///
/// Ranking (lower tier wins; ties broken to keep the result stable and to
/// prefer subscription logins, then original catalog order):
///
/// 1. **Same model, different auth method** - e.g. the active `claude-api`
///    route's key is broken but a `claude-oauth` login for the *same* model is
///    available. This is the least disruptive switch (identical model, just a
///    different credential) and is exactly the case cross-provider failover
///    cannot currently handle.
/// 2. **Same provider, different model** - stay on the provider the user chose
///    when only a sibling model is usable.
/// 3. **Different provider** - last resort cross-provider hop.
///
/// Returns `None` when no *available* route other than the current one exists.
pub fn pick_next_fallback_route(
    routes: &[ModelRoute],
    current_model: &str,
    current_provider: &str,
    current_api_method: &str,
) -> Option<usize> {
    pick_next_fallback_route_with_options(
        routes,
        current_model,
        current_provider,
        current_api_method,
        FallbackPickOptions::default(),
    )
}

/// [`pick_next_fallback_route`] with failure-classification options.
pub fn pick_next_fallback_route_with_options(
    routes: &[ModelRoute],
    current_model: &str,
    current_provider: &str,
    current_api_method: &str,
    options: FallbackPickOptions,
) -> Option<usize> {
    let unknown_method = current_api_method.trim().is_empty();
    routes
        .iter()
        .enumerate()
        .filter(|(_, route)| route.available)
        .filter_map(|(index, route)| {
            let same_model = models_match(&route.model, current_model);
            let same_method = api_methods_match(
                &route.api_method,
                &route.provider,
                current_api_method,
                current_provider,
            );
            let same_provider =
                model_route_provider_labels_match(&route.provider, current_provider)
                    || models_match(&route.provider, current_provider);

            // Never offer the exact route that just failed. When the caller does
            // not know which auth method the failed route used (empty
            // `current_api_method`, e.g. a remote session without route
            // bookkeeping), any same-model route on the same provider could be
            // that exact failed route, so skip those too instead of offering
            // the user a "fallback" that is guaranteed to fail identically.
            if same_model && same_provider && (same_method || unknown_method) {
                return None;
            }

            // A credential failure breaks every route that authenticates with
            // the same credential, not just the failed model. Skip them all so
            // the offer is a route that can plausibly work.
            if options.credential_failure && same_provider && (same_method || unknown_method) {
                return None;
            }

            let tier = if same_model && !same_method {
                0
            } else if same_provider {
                1
            } else {
                2
            };

            // Within a tier, prefer subscription (OAuth) logins, then preserve
            // the catalog's original ordering for determinism.
            let prefers_oauth = u8::from(!api_method_is_oauth(&route.api_method_kind()));

            Some((
                tier,
                model_generation_rank(&route.model),
                prefers_oauth,
                index,
            ))
        })
        .min()
        .map(|(_, _, _, index)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(model: &str, provider: &str, api_method: &str, available: bool) -> ModelRoute {
        ModelRoute {
            model: model.to_string(),
            provider: provider.to_string(),
            api_method: api_method.to_string(),
            available,
            detail: String::new(),
            usage: None,
            cheapness: None,
        }
    }

    #[test]
    fn prefers_same_model_oauth_when_api_key_broken() {
        // The user's exact case: active Claude API-key route is broken, but the
        // same Claude model is reachable via an OAuth login.
        let routes = vec![
            route("claude-sonnet-4", "Anthropic", "claude-api", true),
            route("claude-sonnet-4", "Anthropic", "claude-oauth", true),
            route("gpt-5", "OpenAI", "openai-oauth", true),
        ];
        let pick = pick_next_fallback_route(&routes, "claude-sonnet-4", "Anthropic", "claude-api")
            .expect("a fallback should exist");
        assert_eq!(routes[pick].api_method, "claude-oauth");
        assert_eq!(routes[pick].model, "claude-sonnet-4");
    }

    #[test]
    fn falls_back_to_same_provider_sibling_model() {
        let routes = vec![
            route("claude-opus-4", "Anthropic", "claude-oauth", true),
            route("claude-sonnet-4", "Anthropic", "claude-oauth", true),
        ];
        // Active opus route failed and has no alternate method; offer the
        // sibling Anthropic model rather than jumping providers.
        let pick = pick_next_fallback_route(&routes, "claude-opus-4", "Anthropic", "claude-oauth")
            .expect("a fallback should exist");
        assert_eq!(routes[pick].model, "claude-sonnet-4");
        assert_eq!(routes[pick].provider, "Anthropic");
    }

    #[test]
    fn falls_back_cross_provider_as_last_resort() {
        let routes = vec![
            route("claude-sonnet-4", "Anthropic", "claude-oauth", true),
            route("gpt-5", "OpenAI", "openai-oauth", true),
        ];
        let pick =
            pick_next_fallback_route(&routes, "claude-sonnet-4", "Anthropic", "claude-oauth")
                .expect("a fallback should exist");
        assert_eq!(routes[pick].provider, "OpenAI");
    }

    #[test]
    fn skips_unavailable_routes() {
        let routes = vec![
            route("claude-sonnet-4", "Anthropic", "claude-api", true),
            route("claude-sonnet-4", "Anthropic", "claude-oauth", false),
            route("gpt-5", "OpenAI", "openai-oauth", false),
        ];
        // The only same-model alt is unavailable and the cross-provider option
        // is unavailable too, so there is nothing to offer.
        assert!(
            pick_next_fallback_route(&routes, "claude-sonnet-4", "Anthropic", "claude-api")
                .is_none()
        );
    }

    #[test]
    fn returns_none_when_only_current_route_exists() {
        let routes = vec![route("gpt-5", "OpenAI", "openai-oauth", true)];
        assert!(pick_next_fallback_route(&routes, "gpt-5", "OpenAI", "openai-oauth").is_none());
    }

    #[test]
    fn cross_provider_prefers_oauth_over_api_key() {
        let routes = vec![
            route("claude-sonnet-4", "Anthropic", "claude-oauth", true),
            route("gpt-5", "OpenAI", "openai-api", true),
            route("gpt-5", "OpenAI", "openai-oauth", true),
        ];
        let pick =
            pick_next_fallback_route(&routes, "claude-sonnet-4", "Anthropic", "claude-oauth")
                .expect("a fallback should exist");
        assert_eq!(routes[pick].provider, "OpenAI");
        assert_eq!(routes[pick].api_method, "openai-oauth");
    }

    #[test]
    fn unknown_method_never_offers_same_model_same_provider() {
        // Remote session without route bookkeeping: the failed api_method is
        // unknown, so a same-model/same-provider route could be the exact
        // failed route and must not be offered.
        let routes = vec![
            route("gpt-5.5", "OpenAI", "openai-oauth", true),
            route("claude-sonnet-4", "Anthropic", "claude-oauth", true),
        ];
        let pick = pick_next_fallback_route(&routes, "gpt-5.5", "OpenAI", "")
            .expect("a fallback should exist");
        assert_eq!(routes[pick].provider, "Anthropic");
    }

    #[test]
    fn credential_failure_skips_sibling_models_on_same_credential() {
        // The user's exact case: an expired OpenAI OAuth session. Every OpenAI
        // OAuth model is equally broken, so offer another provider instead of
        // a sibling model behind the same dead login.
        let routes = vec![
            route("gpt-5.5", "OpenAI", "openai-oauth", true),
            route("gpt-5.4", "OpenAI", "openai-oauth", true),
            route("claude-sonnet-4", "Anthropic", "claude-oauth", true),
        ];
        let options = FallbackPickOptions {
            credential_failure: true,
        };
        let pick = pick_next_fallback_route_with_options(
            &routes,
            "gpt-5.5",
            "OpenAI",
            "openai-oauth",
            options,
        )
        .expect("a fallback should exist");
        assert_eq!(routes[pick].provider, "Anthropic");
    }

    #[test]
    fn credential_failure_still_offers_other_method_same_provider() {
        // A broken OAuth session does not implicate the API key: same-model
        // different-method remains the best offer.
        let routes = vec![
            route("gpt-5.5", "OpenAI", "openai-oauth", true),
            route("gpt-5.5", "OpenAI", "openai-api", true),
        ];
        let options = FallbackPickOptions {
            credential_failure: true,
        };
        let pick = pick_next_fallback_route_with_options(
            &routes,
            "gpt-5.5",
            "OpenAI",
            "openai-oauth",
            options,
        )
        .expect("a fallback should exist");
        assert_eq!(routes[pick].api_method, "openai-api");
    }

    #[test]
    fn credential_failure_with_unknown_method_skips_whole_provider() {
        // Unknown failed method + credential failure: any same-provider route
        // could share the broken credential, so hop providers.
        let routes = vec![
            route("gpt-5.5", "OpenAI", "openai-oauth", true),
            route("gpt-5.5", "OpenAI", "openai-api", true),
            route("gpt-5.4", "OpenAI", "openai-oauth", true),
            route("claude-sonnet-4", "Anthropic", "claude-oauth", true),
        ];
        let options = FallbackPickOptions {
            credential_failure: true,
        };
        let pick = pick_next_fallback_route_with_options(&routes, "gpt-5.5", "OpenAI", "", options)
            .expect("a fallback should exist");
        assert_eq!(routes[pick].provider, "Anthropic");
    }

    #[test]
    fn classifies_credential_failures() {
        assert!(error_looks_like_credential_failure(
            "Claude OAuth refresh token was previously rejected by Anthropic and cannot be refreshed. Run `jcode login --provider claude` to mint a fresh token."
        ));
        assert!(error_looks_like_credential_failure(
            "OpenAI token refresh failed; run /login to re-authenticate: refresh_token_invalidated"
        ));
        assert!(error_looks_like_credential_failure(
            "Your session has ended. Please log in again."
        ));
        assert!(error_looks_like_credential_failure(
            "Anthropic API error (401 Unauthorized): authentication_error invalid x-api-key"
        ));
        // Observed auth-failure wave: expired OAuth + revoked refresh token.
        // The wave detector depends on these exact shapes classifying true.
        assert!(error_looks_like_credential_failure(
            "task failed: Anthropic API error (401 Unauthorized)"
        ));
        assert!(error_looks_like_credential_failure(
            "invalid_grant: refresh token invalid"
        ));
        assert!(error_looks_like_credential_failure(
            "provider returned Unauthorized"
        ));
        assert!(!error_looks_like_credential_failure(
            "429 rate limit exceeded, retry after 30s"
        ));
        assert!(!error_looks_like_credential_failure(
            "500 internal server error"
        ));
    }
}

#[cfg(test)]
mod generation_tests {
    use super::*;

    #[test]
    fn frontier_versions_reject_aliases_invalid_numbers_and_overflow() {
        for model in [
            "gpt-latest",
            "gpt-6.x",
            "gpt-+9.8",
            "gpt-184467440737095516160.1",
            "gpt-6.1000",
        ] {
            assert_eq!(frontier_gpt_version(model), None, "{model}");
        }
        assert_eq!(frontier_gpt_version("gpt-6.2"), Some((6, 2)));
    }

    fn route(model: &str, provider: &str, api_method: &str) -> ModelRoute {
        ModelRoute {
            model: model.to_string(),
            provider: provider.to_string(),
            api_method: api_method.to_string(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        }
    }

    #[test]
    fn prefers_latest_generation_over_catalog_order() {
        let routes = vec![
            route("claude-fable-5", "Anthropic", "claude-oauth"),
            route("claude-opus-5-5", "Anthropic", "claude-oauth"),
        ];
        let pick = pick_next_fallback_route(&routes, "gpt-6-astra", "OpenAI", "openai-oauth")
            .expect("fallback");
        assert_eq!(routes[pick].model, "claude-opus-5-5");
    }
}

/// Pool key for a route's billing identity, matching the account pool's keys
/// (`claude:<label>`, `openai:<label>`, `anthropic-api`, `openai-api`, ...).
/// Unlabeled OAuth routes return `None` because they name no account.
pub fn route_pool_key(api_method: &str) -> Option<String> {
    let api_method = api_method.trim();
    if let Some((method, label)) = api_method.split_once('@') {
        let provider = match method {
            "claude-oauth" => "claude",
            "openai-oauth" => "openai",
            _ => return None,
        };
        return Some(format!("{provider}:{label}"));
    }
    if let Some(profile) = api_method.strip_prefix("openai-compatible:") {
        let profile = profile.trim();
        return (!profile.is_empty()).then(|| profile.to_string());
    }
    match api_method {
        "claude-oauth" | "openai-oauth" | "remote-catalog" | "current" | "openai-compatible"
        | "" => None,
        "claude-api" | "anthropic-api" | "anthropic-api-key" => Some("anthropic-api".into()),
        "openai-api" | "openai-api-key" => Some("openai-api".into()),
        "https" => Some("antigravity".into()),
        "code-assist-oauth" => Some("gemini".into()),
        "jcode-subscription" => Some("jcode".into()),
        "grok-build" | "grok-build-acp" => Some("grok-build".into()),
        other => Some(other.into()),
    }
}

/// [`route_pool_key`] for a route whose emitting provider is known. Antigravity's
/// official ACP transport reports the generic `acp` api_method, but its billing
/// identity is the same `antigravity` pool member as its legacy `https` routes.
pub fn route_pool_key_for_provider(api_method: &str, provider_label: &str) -> Option<String> {
    match ModelRouteApiMethod::parse_for_provider(api_method, provider_label) {
        ModelRouteApiMethod::Antigravity => Some("antigravity".into()),
        _ => route_pool_key(api_method),
    }
}

/// The single account-router ranking shared by every fallback path
/// (automatic countdown, manual Ctrl+Y offer, and server-side failover):
/// the user's pool order first, then the newest-generation model, then the
/// legacy affinity tiers, OAuth before API key, and catalog order.
///
/// Routes whose pool key is absent from `pool_members` rank after every
/// pooled route but are still eligible.
pub fn rank_fallback_routes(
    routes: &[ModelRoute],
    current_model: &str,
    current_provider: &str,
    current_api_method: &str,
    options: FallbackPickOptions,
    pool_members: &[String],
) -> Vec<usize> {
    let unknown_method = current_api_method.trim().is_empty();
    let mut ranked: Vec<_> = routes
        .iter()
        .enumerate()
        .filter(|(_, route)| route.available)
        .filter_map(|(index, route)| {
            let same_model = models_match(&route.model, current_model);
            // Different saved accounts are different credentials: a spent
            // `claude-oauth@fox` must not exclude `claude-oauth@otter`.
            let same_method = api_methods_match(
                &route.api_method,
                &route.provider,
                current_api_method,
                current_provider,
            ) && match (
                crate::oauth_account_label(&route.api_method),
                crate::oauth_account_label(current_api_method),
            ) {
                (Some(a), Some(b)) => a == b,
                // An unlabeled serverless source is the relay's default vault
                // account. A spent default must still account-route to an
                // explicitly named sibling instead of leaving the provider.
                (Some(_), None) => !current_provider.eq_ignore_ascii_case("serverless"),
                _ => true,
            };
            let same_provider =
                model_route_provider_labels_match(&route.provider, current_provider)
                    || models_match(&route.provider, current_provider);
            // The relay is named `serverless`, while catalog rows have names
            // like `Claude (work)`. Compare the qualified credential itself.
            if current_provider.eq_ignore_ascii_case("serverless")
                && same_method
                && route_pool_key(current_api_method).is_some()
                && (same_model || options.credential_failure)
            {
                return None;
            }
            if same_model && same_provider && (same_method || unknown_method) {
                return None;
            }
            if options.credential_failure && same_provider && (same_method || unknown_method) {
                return None;
            }
            let pool_position = route_pool_key_for_provider(&route.api_method, &route.provider)
                .and_then(|key| pool_members.iter().position(|member| *member == key))
                .unwrap_or(usize::MAX);
            let tier = if same_model && !same_method {
                0
            } else if same_provider {
                1
            } else {
                2
            };
            let prefers_oauth = u8::from(!api_method_is_oauth(&route.api_method_kind()));
            Some((
                (
                    pool_position,
                    model_generation_rank(&route.model),
                    tier,
                    prefers_oauth,
                ),
                index,
            ))
        })
        .collect();
    ranked.sort();
    ranked.into_iter().map(|(_, index)| index).collect()
}

#[cfg(test)]
mod unified_rank_tests {
    use super::*;

    fn route(model: &str, api_method: &str) -> ModelRoute {
        let provider = if model.starts_with("claude") {
            "Anthropic"
        } else {
            "OpenAI"
        };
        ModelRoute {
            model: model.into(),
            provider: provider.into(),
            api_method: api_method.into(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        }
    }

    #[test]
    fn serverless_fallback_skips_failed_vault_identity_not_other_login() {
        let routes = [
            route("claude-opus", "claude-oauth@work"),
            route("claude-other", "claude-oauth@work"),
            route("claude-opus", "claude-oauth@home"),
        ];
        let options = FallbackPickOptions {
            credential_failure: error_looks_like_credential_failure(
                "selected serverless account is cooling down",
            ),
        };
        assert_eq!(
            rank_fallback_routes(
                &routes,
                "claude-opus",
                "serverless",
                "claude-oauth@work",
                options,
                &[]
            ),
            vec![2]
        );
    }

    #[test]
    fn discovered_future_frontier_wins_in_both_fallback_paths() {
        // These models need not exist in the bundled arrays. Routes represent
        // the live discovery output consumed by the TUI and server.
        for future in [
            "gpt-6.3-astra",
            "gpt-6.2-astra",
            "gpt-42.7-aurora",
            "openai/gpt-42.7-aurora",
        ] {
            let routes = vec![
                route("gpt-6.1-sol", "openai-oauth@fox"),
                route(future, "openai-oauth@fox"),
            ];
            let ranked = rank_fallback_routes(
                &routes,
                "gemini-4-neon-low",
                "Antigravity",
                "https",
                FallbackPickOptions::default(),
                &["openai:fox".into()],
            );
            assert_eq!(ranked, vec![1, 0], "{future}");
            assert_eq!(
                pick_next_fallback_route(&routes, "gemini-4-neon-low", "Antigravity", "https",),
                Some(1),
                "{future}"
            );
        }
    }

    #[test]
    fn claude_fallback_ranks_live_releases_on_the_same_account() {
        let routes = [
            route("claude-opus-5-5", "claude-oauth@work"),
            route("claude-opus-5-6", "claude-oauth@work"),
            route("claude-opus-99-1-fast", "claude-oauth@work"),
            route("claude-opus-6-2", "claude-oauth@work"),
            route("claude-opus-6-10-20991201", "claude-oauth@work"),
        ];
        assert_eq!(
            rank_fallback_routes(
                &routes,
                "gpt-6.3-astra",
                "OpenAI",
                "openai-oauth",
                FallbackPickOptions::default(),
                &["claude:work".into()]
            ),
            vec![4, 3, 1, 0, 2]
        );
        assert_eq!(
            pick_next_fallback_route(&routes, "gpt-6.3-astra", "OpenAI", "openai-oauth"),
            Some(4)
        );
        for id in [
            "anthropic/claude-opus-6.10",
            "eu.anthropic.claude-opus-6-10-v1:0",
            "CLAUDE-OPUS-6-10[1m]",
        ] {
            assert_eq!(
                model_generation_rank(id),
                model_generation_rank(&routes[4].model)
            );
        }
        assert_ne!(
            model_generation_rank("claude-sonnet-4-20250514"),
            usize::MAX
        );
    }

    #[test]
    fn serverless_keeps_astra_on_the_next_account_when_available() {
        let mut routes = vec![
            route("gpt-6.3-astra", "openai-oauth@spent"),
            route("gpt-6.1-sol", "openai-oauth@fox"),
            route("gpt-6.3-astra", "openai-oauth@fox"),
        ];
        let rank = |routes: &[ModelRoute]| {
            rank_fallback_routes(
                routes,
                "gpt-6.3-astra",
                "serverless",
                "openai-oauth@spent",
                FallbackPickOptions {
                    credential_failure: true,
                },
                &["openai:fox".into()],
            )
        };
        assert_eq!(rank(&routes), vec![2, 1]);
        routes[2].available = false;
        assert_eq!(rank(&routes), vec![1]);
    }

    #[test]
    fn discovered_generation_is_numeric_and_respects_availability_and_pool_order() {
        let mut routes = vec![
            route("gpt-6.2-astra", "openai-oauth@fox"),
            route("gpt-6.10-aurora", "openai-oauth@fox"),
            route("gpt-99.1-aurora", "openai-oauth@otter"),
            route("gpt-98.1-aurora", "openai-oauth@fox"),
        ];
        routes[3].available = false;
        let ranked = rank_fallback_routes(
            &routes,
            "gemini-4-neon-low",
            "Antigravity",
            "https",
            FallbackPickOptions::default(),
            &["openai:fox".into(), "openai:otter".into()],
        );
        assert_eq!(ranked, vec![1, 0, 2]);
    }

    #[test]
    fn unknown_models_are_not_unconditionally_promoted() {
        let flagship = model_generation_rank("gpt-6.1-sol");
        for model in [
            "gpt-99-mini",
            "gpt-99-nano",
            "gpt-99-pro",
            "gpt-99-healthcare",
            "gpt-99-astra-healthcare",
            "gpt-99-code",
            "gpt-99-coder",
            "gpt-99-moderation",
            "gpt-99-rerank",
            "gpt-99-codex",
            "gpt-99-codex-spark",
            "gpt-99-audio",
            "gpt-99-image",
            "gpt-99[web]",
            "gpt-latest",
            "gpt-4.1-unknown",
            "arbitrary-future-model",
            "gpt-999999999999999999999",
        ] {
            assert!(model_generation_rank(model) > flagship, "{model}");
        }
        assert_eq!(
            model_generation_rank(" OpenAI/GPT-6.2-Astra-20261201[1m] "),
            model_generation_rank("gpt-6.2-astra")
        );
    }

    #[test]
    fn pool_order_then_newest_generation() {
        let routes = vec![
            route("gpt-6.1-sol", "openai-api"),
            route("claude-fable-5", "claude-oauth@claude-fox"),
            route("claude-opus-5-5", "claude-oauth@claude-fox"),
            route("claude-opus-5-5", "claude-oauth@claude-otter"),
        ];
        let pool: Vec<String> = ["claude:claude-fox", "claude:claude-otter", "openai-api"]
            .map(String::from)
            .into();
        let ranked = rank_fallback_routes(
            &routes,
            "gpt-6.1-sol",
            "OpenAI",
            "openai-oauth@openai-fox",
            FallbackPickOptions::default(),
            &pool,
        );
        assert_eq!(ranked, vec![2, 1, 3, 0]);
    }
}

#[cfg(test)]
mod unified_rank_account_tests {
    use super::*;

    #[test]
    fn spent_account_does_not_exclude_sibling_account() {
        let routes = vec![ModelRoute {
            model: "claude-opus-5-5".into(),
            provider: "Anthropic".into(),
            api_method: "claude-oauth@claude-otter".into(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        }];
        let ranked = rank_fallback_routes(
            &routes,
            "claude-opus-5-5",
            "Anthropic",
            "claude-oauth@claude-fox",
            FallbackPickOptions {
                credential_failure: true,
            },
            &["claude:claude-fox".into(), "claude:claude-otter".into()],
        );
        assert_eq!(ranked, vec![0]);
    }

    #[test]
    fn route_pool_key_maps_transport_methods_to_account_pool_keys() {
        assert_eq!(route_pool_key("https").as_deref(), Some("antigravity"));
        assert_eq!(
            route_pool_key("code-assist-oauth").as_deref(),
            Some("gemini")
        );
        assert_eq!(
            route_pool_key("jcode-subscription").as_deref(),
            Some("jcode")
        );
        assert_eq!(
            route_pool_key("grok-build-acp").as_deref(),
            Some("grok-build")
        );
        assert_eq!(
            route_pool_key("openai-compatible:zai").as_deref(),
            Some("zai")
        );
        assert_eq!(route_pool_key("remote-catalog"), None);
        // #2543: Antigravity's official ACP transport shares the pool member
        // of its legacy `https` routes; a generic ACP agent does not.
        for method in ["acp", "cli", "https"] {
            assert_eq!(
                route_pool_key_for_provider(method, "Antigravity").as_deref(),
                Some("antigravity")
            );
        }
        assert_eq!(
            route_pool_key_for_provider("acp", "Other Agent").as_deref(),
            Some("acp")
        );
    }

    #[test]
    fn antigravity_route_respects_pool_priority_and_excludes_sibling_on_quota() {
        // `https` is the legacy transport, `acp` the official agy runtime (#2543).
        for method in ["https", "acp"] {
            let routes = vec![
                ModelRoute {
                    model: "gemini-4-neon-high".into(),
                    provider: "Antigravity".into(),
                    api_method: method.into(),
                    available: true,
                    detail: String::new(),
                    usage: None,
                    cheapness: None,
                },
                ModelRoute {
                    model: "claude-opus-5-5".into(),
                    provider: "Anthropic".into(),
                    api_method: "claude-oauth@claude-otter".into(),
                    available: true,
                    detail: String::new(),
                    usage: None,
                    cheapness: None,
                },
            ];
            // Failing on Antigravity quota excludes sibling Antigravity models and picks next pool member.
            let ranked = rank_fallback_routes(
                &routes,
                "gemini-4-neon-low",
                "Antigravity",
                method,
                FallbackPickOptions {
                    credential_failure: true,
                },
                &["antigravity".into(), "claude:claude-otter".into()],
            );
            assert_eq!(ranked, vec![1], "{method}");

            // Failing on OpenAI picks priority-0 Antigravity before priority-1 Claude.
            let ranked_from_openai = rank_fallback_routes(
                &routes,
                "gpt-5.4",
                "OpenAI",
                "openai-oauth@openai-otter",
                FallbackPickOptions {
                    credential_failure: true,
                },
                &["antigravity".into(), "claude:claude-otter".into()],
            );
            assert_eq!(ranked_from_openai, vec![0, 1], "{method}");
        }
    }
}

#[cfg(test)]
mod missing_credential_tests {
    use super::error_looks_like_credential_failure;

    #[test]
    fn missing_cursor_credentials_count_as_credential_failure() {
        assert!(error_looks_like_credential_failure(
            "Cursor API key not found. Set CURSOR_API_KEY env var, or run `/login cursor` to configure."
        ));
        assert!(error_looks_like_credential_failure(
            "Cursor login expired (refresh failed). Run `cursor-agent login` or `/login cursor`."
        ));
    }
}

#[cfg(test)]
mod serverless_default_account_routing_tests {
    use super::*;

    #[test]
    fn spent_serverless_default_routes_to_named_same_provider_account() {
        let route = |model: &str, provider: &str, method: &str| ModelRoute {
            model: model.to_string(),
            provider: provider.to_string(),
            api_method: method.to_string(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        };
        let routes = vec![
            route(
                "claude-opus-5-5",
                "Claude (claude-otter)",
                "claude-oauth@claude-otter",
            ),
            route(
                "gpt-6.3-astra",
                "OpenAI (openai-otter)",
                "openai-oauth@openai-otter",
            ),
        ];
        let pool = vec![
            "openai:openai-otter".to_string(),
            "claude:claude-otter".to_string(),
        ];
        let ranked = rank_fallback_routes(
            &routes,
            "gpt-6.3-astra",
            "serverless",
            "openai-oauth",
            FallbackPickOptions {
                credential_failure: true,
            },
            &pool,
        );
        assert_eq!(ranked.first(), Some(&1));
    }
}
