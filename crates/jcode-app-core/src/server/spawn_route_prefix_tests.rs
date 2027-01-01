//! Worker-role model specs the ACP selectors send must resolve to the provider
//! and account they name. These cover the daemon half of that contract.

use super::*;

fn coordinator(
    model: Option<&str>,
    provider_key: Option<&str>,
    route_api_method: Option<&str>,
) -> CoordinatorSpawnIdentity {
    CoordinatorSpawnIdentity {
        model: model.map(str::to_string),
        provider_key: provider_key.map(str::to_string),
        route_api_method: route_api_method.map(str::to_string),
        allow_account_failover: false,
        is_canary: false,
    }
}

/// The spawn provider key must agree with the route prefix the ACP selectors
/// send. An account-qualified prefix used to fall through to the global
/// heuristic, where the `@` made `provider_for_model` report `openrouter`, so a
/// worker bound for one OAuth account landed on the aggregator.
#[test]
fn spawn_provider_key_matches_the_route_prefix_the_selectors_send() {
    for (spec, expected) in [
        ("claude-oauth@work:claude-opus-4-6", "claude-oauth@work"),
        ("openai-oauth@a:gpt-future", "openai-oauth@a"),
        ("claude-oauth:claude-opus-4-6", "claude"),
        ("claude-api:claude-opus-4-6", "claude"),
        ("copilot:gpt-5.2-codex", "copilot"),
        ("gemini:gemini-3-pro", "gemini"),
        ("openrouter:anthropic/claude-opus-4-6", "openrouter"),
        ("anthropic/claude-opus-4-6@OpenAI", "openrouter"),
    ] {
        assert_eq!(
            provider_key_for_spawn_model(Some(spec), None).as_deref(),
            Some(expected),
            "spec {spec}"
        );
    }
}

/// Regression: a role selector that stored the bare model name was resolved
/// with the daemon's global provider heuristic, which maps `gpt-*` to native
/// OpenAI. A Copilot session's worker must stay on the Copilot account.
#[test]
fn resolve_swarm_spawn_model_keeps_a_copilot_session_worker_on_copilot() {
    let parent = coordinator(Some("copilot:gpt-5.2"), Some("copilot"), Some("copilot"));
    let qualified =
        resolve_swarm_spawn_selection(Some("copilot:gpt-5.2-codex".into()), None, &parent);
    assert_eq!(qualified.model.as_deref(), Some("copilot:gpt-5.2-codex"));
    assert_eq!(qualified.provider_key.as_deref(), Some("copilot"));

    // The same choice sent bare lands on native OpenAI instead: that is why the
    // ACP selectors have to send the qualified spec.
    let bare = resolve_swarm_spawn_selection(Some("gpt-5.2-codex".into()), None, &parent);
    assert_eq!(bare.provider_key.as_deref(), Some("openai"));
}

/// A role override naming one OAuth account must spawn on that account, not on
/// the coordinator's account or on the aggregator.
#[test]
fn resolve_swarm_spawn_model_keeps_an_account_qualified_worker_on_its_account() {
    let parent = coordinator(
        Some("claude-oauth@work:claude-opus-4-6"),
        Some("claude-oauth@work"),
        Some("claude-oauth@work"),
    );
    let selection = resolve_swarm_spawn_selection(
        Some("claude-oauth@work:claude-opus-4-6".into()),
        None,
        &parent,
    );
    assert_eq!(selection.provider_key.as_deref(), Some("claude-oauth@work"));
}
