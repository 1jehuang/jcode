use crate::AuthRoute;

pub fn normalize_model_route_provider_label(value: &str) -> String {
    value
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '_', '-'], "")
}

pub fn model_route_provider_labels_match(route_provider: &str, current_provider: &str) -> bool {
    let route = normalize_model_route_provider_label(route_provider);
    let current = normalize_model_route_provider_label(current_provider);
    if route.is_empty() || current.is_empty() {
        return false;
    }
    if route == current {
        return true;
    }

    matches!(
        (current.as_str(), route.as_str()),
        ("claude" | "anthropic", "anthropic" | "claude")
            | ("openai", "openai")
            | ("gemini" | "google", "gemini" | "google")
            | ("antigravity", "antigravity")
            | (
                "copilot" | "copilotcode" | "githubcopilot",
                "copilot" | "githubcopilot"
            )
            | ("cursor" | "cursor(api)", "cursor" | "cursor(api)")
            | ("bedrock" | "awsbedrock", "bedrock" | "awsbedrock")
            | ("openrouter", "openrouter" | "auto")
    )
}

pub fn model_route_provider_labels_related(route_provider: &str, login_provider: &str) -> bool {
    let route = normalize_model_route_provider_label(route_provider);
    let login = normalize_model_route_provider_label(login_provider);
    if route.is_empty() || login.is_empty() {
        return false;
    }
    if route == login || route.contains(&login) || login.contains(&route) {
        return true;
    }
    model_route_provider_labels_match(&route, &login)
}

pub fn model_route_provider_matches_key(
    route_provider_key: Option<&str>,
    route_provider_label: &str,
    desired_provider: &str,
) -> bool {
    let desired_provider = desired_provider.trim();
    if desired_provider.is_empty() {
        return false;
    }
    // Fold the dual-auth (Anthropic/OpenAI OAuth-vs-API) vocabularies onto their
    // canonical session key first, so a config `default_provider =
    // "anthropic-api"` matches a route whose key is `claude-api` -- while still
    // keeping the API-vs-OAuth distinction (`claude-api` must NOT match
    // `claude-oauth`/`claude`). Without this fold the two spellings of the same
    // route normalize differently ("anthropicapi" != "claudeapi") and the model
    // picker fails to mark the user's actual default route.
    //
    // Only the explicit-credential desired keys (`claude-api`, `openai-oauth`,
    // ...) get this strict treatment. A bare desired alias (`claude`,
    // `anthropic`, `openai`) pins no credential, so it keeps the historical
    // auth-method-agnostic label match below and can light up either route.
    let desired_pins_credential = AuthRoute::parse_explicit_credential_prefix(desired_provider);
    if let Some(desired_route) = desired_pins_credential {
        let desired_key = desired_route.session_provider_key();
        if let Some(route_provider_key) = route_provider_key {
            let route_folded = AuthRoute::parse(route_provider_key)
                .map(|route| route.session_provider_key())
                .unwrap_or(route_provider_key);
            return normalize_model_route_provider_label(route_folded)
                == normalize_model_route_provider_label(desired_key);
        }
        // No structured route key to compare against: the bare label cannot
        // distinguish OAuth from API, so a credential-pinned default cannot be
        // confirmed for this route.
        return false;
    }
    if let Some(route_provider_key) = route_provider_key
        && normalize_model_route_provider_label(route_provider_key)
            == normalize_model_route_provider_label(desired_provider)
    {
        return true;
    }
    model_route_provider_labels_match(route_provider_label, desired_provider)
}
