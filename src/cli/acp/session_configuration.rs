//! ACP model and reasoning effort configuration presentation.

use super::*;

pub(super) const CONFIG_ID_MODEL: &str = "model";
pub(super) const CONFIG_ID_EFFORT: &str = "reasoning_effort";

/// Value of a role model option that clears the session override so the role
/// falls back to its configured default. Not a model id, so it can never
/// collide with a real model.
pub(super) const ROLE_MODEL_DEFAULT_VALUE: &str = "default";

/// Worker-role model selectors exposed as ACP config options: the config
/// option id, its human-readable label, and the daemon's role name used by
/// `Request::SetAgentModel`.
///
/// `category` is `model_config`, not `model`. Clients resolve the session's own
/// model by category, and at least one ACP client keeps the *last* option whose
/// category is `model`; a role option there would hijack that lookup. The spec
/// asks clients to render `model_config` options beside the model selector,
/// which is exactly where these belong.
pub(super) const ROLE_MODEL_OPTIONS: [(&str, &str, &str); 5] = [
    ("swarm_model", "Swarm worker model", "swarm"),
    ("memory_model", "Memory extraction model", "memory"),
    ("review_model", "Code review model", "review"),
    ("judge_model", "Judge model", "judge"),
    ("ambient_model", "Ambient model", "ambient"),
];

/// The daemon role a config option id targets, if it selects a role model.
pub(super) fn role_for_config_id(config_id: &str) -> Option<&'static str> {
    ROLE_MODEL_OPTIONS
        .iter()
        .find(|(id, _, _)| *id == config_id)
        .map(|(_, _, role)| *role)
}

pub(super) fn acp_available_commands() -> Vec<Value> {
    vec![
        json!({
            "name": "model",
            "description": "Switch the model for this session, or show the current model",
            "input": { "hint": "model id (optional)" },
        }),
        json!({
            "name": "models",
            "description": "List models available from the active provider",
        }),
        json!({
            "name": "effort",
            "description": "Set reasoning effort, or show the current effort",
            "input": { "hint": "none|minimal|low|medium|high|xhigh|max (optional)" },
        }),
    ]
}

pub(super) fn insert_session_configuration(result: &mut Value, state: &SessionUiState) {
    let Some(object) = result.as_object_mut() else {
        return;
    };
    let config_options = session_config_options(state);
    if !config_options.is_empty() {
        object.insert("configOptions".to_string(), Value::Array(config_options));
    }
    if let Some(models) = session_models(state) {
        object.insert("models".to_string(), models);
    }
}

pub(super) fn session_models(state: &SessionUiState) -> Option<Value> {
    let current = state.model.as_deref()?;
    let mut models = state.available_models.clone();
    if !models.iter().any(|candidate| candidate == current) {
        models.insert(0, current.to_string());
    }
    Some(json!({
        "availableModels": models
            .into_iter()
            .map(|model| json!({ "modelId": model, "name": model }))
            .collect::<Vec<_>>(),
        "currentModelId": current,
    }))
}

pub(super) fn available_efforts(state: &SessionUiState) -> Vec<&'static str> {
    crate::provider::inferred_reasoning_efforts(
        state.provider_name.as_deref(),
        state.model.as_deref(),
    )
    .into_iter()
    // `swarm` is a TUI sentinel, not provider effort levels.
    .filter(|effort| !effort.starts_with("swarm"))
    .collect()
}

/// The effort the session actually runs with, restricted to `efforts`.
///
/// An explicitly recorded effort wins. Otherwise report the provider's
/// documented default (DeepSeek runs at `high`, not `medium`). ACP selects need
/// a concrete `currentValue`, so only an unknown default falls back to a
/// presentation rung. `None` when the model has no effort ladder.
pub(super) fn effective_effort<'a>(
    state: &'a SessionUiState,
    efforts: &[&'a str],
) -> Option<&'a str> {
    if efforts.is_empty() {
        return None;
    }
    let recorded = state
        .reasoning_effort
        .as_deref()
        .filter(|effort| efforts.contains(effort));
    let provider_default = || {
        crate::provider::default_reasoning_effort(
            state.provider_name.as_deref(),
            state.model.as_deref(),
        )
        .filter(|effort| efforts.contains(effort))
    };
    Some(recorded.or_else(provider_default).unwrap_or_else(|| {
        if efforts.contains(&"medium") {
            "medium"
        } else {
            efforts[0]
        }
    }))
}

/// Build the ACP `configOptions` array (model selector plus reasoning effort)
/// from the current session provider state. Empty when the daemon reported no
/// usable model state.
pub(super) fn session_config_options(state: &SessionUiState) -> Vec<Value> {
    let mut options = Vec::new();

    if let Some(model) = state.model.as_deref() {
        let mut models = state.available_models.clone();
        if !models.iter().any(|candidate| candidate == model) {
            models.insert(0, model.to_string());
        }
        let select_options: Vec<Value> = models
            .iter()
            .map(|name| json!({ "value": name, "name": name }))
            .collect();
        options.push(json!({
            "type": "select",
            "id": CONFIG_ID_MODEL,
            "name": "Model",
            "category": "model",
            "currentValue": model,
            "options": select_options,
        }));
    }

    let efforts = available_efforts(state);
    if let Some(current) = effective_effort(state, &efforts) {
        let select_options: Vec<Value> = efforts
            .iter()
            .map(|name| json!({ "value": name, "name": name }))
            .collect();
        options.push(json!({
            "type": "select",
            "id": CONFIG_ID_EFFORT,
            "name": "Reasoning effort",
            "category": "thought_level",
            "currentValue": current,
            "options": select_options,
        }));
    }

    options.extend(role_model_options(state));

    options
}

/// Prefix that pins this session's own provider and auth route, from the
/// identity the daemon reports on `History`.
///
/// A worker-role override is stored as a model spec and re-resolved by the
/// daemon when the worker starts, so the spec has to carry the provider: the
/// daemon resolves a bare name with its global provider heuristic, which put a
/// Copilot session's `gpt-*` worker on native OpenAI instead of the session's
/// Copilot account. Route metadata is the exact source for this, but `History`
/// deliberately ships model names without routes, so the session identity
/// answers the same question until a catalog reply carries them.
///
/// `None` when the provider is unrecognized, or when a dual-auth provider's
/// credential mode is unknown: there is nothing truthful to qualify with, and a
/// guessed prefix would be worse than the bare name.
pub(super) fn session_route_prefix(state: &SessionUiState) -> Option<String> {
    use crate::provider::{
        AuthMode, AuthRoute, DualAuthProvider, ResolvedCredential, parse_provider_hint,
        provider_key, provider_key_from_hint,
    };
    let name = state.provider_name.as_deref()?;
    // `History` reports the provider's display label (`GitHub Copilot`,
    // `Anthropic`), not a machine key, so accept both vocabularies. A direct
    // OpenAI-compatible profile is reported by its display name and routes on
    // its profile id.
    let base = match provider_key_from_hint(Some(name))
        .or_else(|| parse_provider_hint(name).map(provider_key))
    {
        Some(key) => {
            let dual = match key {
                "claude" => Some(DualAuthProvider::Anthropic),
                "openai" => Some(DualAuthProvider::OpenAI),
                _ => None,
            };
            match dual {
                // A dual-auth provider needs the credential mode too: `claude`
                // and `claude-api` bill different accounts, and the daemon
                // reported which one this session uses.
                Some(dual) => {
                    let mode = match state.resolved_credential? {
                        ResolvedCredential::Oauth => AuthMode::Oauth,
                        ResolvedCredential::ApiKey => AuthMode::ApiKey,
                    };
                    AuthRoute::new(dual, mode).model_prefix().to_string()
                }
                None => key.to_string(),
            }
        }
        None => crate::provider_catalog::openai_compatible_profile_id_for_display_name(name)?
            .to_string(),
    };
    let Some(label) = state.oauth_account_label.as_deref() else {
        return Some(base);
    };
    let with_account = format!("{base}@{label}");
    // Only keep the account when it round-trips as a routed account method; a
    // label the router would reject must not produce an unroutable spec.
    if crate::provider::oauth_account_label(&with_account).is_some() {
        Some(with_account)
    } else {
        Some(base)
    }
}

/// Model specs the worker-role selectors offer, as `(value, description)`.
///
/// Values come from route metadata when the daemon reported it: that is the
/// exact provider, auth route and OAuth account the host displayed, produced by
/// the same `routed_model_spec` the TUI picker saves. Otherwise the session's
/// own route prefix qualifies each bare catalog name, which keeps a worker on
/// the session's provider instead of the daemon's global heuristic.
pub(super) fn role_model_choices(state: &SessionUiState) -> Vec<(String, String)> {
    if !state.available_model_routes.is_empty() {
        let mut choices: Vec<(String, String)> =
            Vec::with_capacity(state.available_model_routes.len());
        for route in &state.available_model_routes {
            // A route the daemon marks unavailable cannot run a worker, and the
            // catalog uses unavailable entries as placeholders
            // (`openrouter models`, `copilot models`). Offering one would let
            // the host store an override that saves fine and then fails when
            // the worker starts, so match the picker and refuse to list them.
            if !route.available || !crate::provider::is_listable_model_name(&route.model) {
                continue;
            }
            let value =
                crate::provider::RouteSelection::from_model_route(route).routed_model_spec();
            if choices.iter().any(|(existing, _)| *existing == value) {
                continue;
            }
            choices.push((value, route.detail.trim().to_string()));
        }
        return choices;
    }
    let prefix = session_route_prefix(state);
    state
        .available_models
        .iter()
        // Same filter on the names-only path: a bare catalog can still carry a
        // loading placeholder.
        .filter(|name| crate::provider::is_listable_model_name(name))
        .map(|name| {
            // A name that already carries a routing separator is left alone:
            // `:` a provider prefix, `@` an OpenRouter provider pin. Either
            // already routes, and re-prefixing would change what was resolved.
            let value = match prefix.as_deref() {
                Some(prefix) if !name.contains([':', '@']) => format!("{prefix}:{name}"),
                _ => name.clone(),
            };
            (value, String::new())
        })
        .collect()
}

/// Per-role model selectors, mirroring the daemon's session-scoped worker
/// routing (`Request::SetAgentModel`).
///
/// Only offered when the daemon reported a model catalog: without one there is
/// nothing to choose from and the host would render an empty selector. Every
/// option always carries the `default` entry first so `currentValue` is valid
/// whether or not a role override is stored, plus the stored override itself
/// when it is not present in the catalog (`inherit`, or a model the active
/// provider no longer lists).
pub(super) fn role_model_options(state: &SessionUiState) -> Vec<Value> {
    if state.available_models.is_empty() && state.available_model_routes.is_empty() {
        return Vec::new();
    }
    let choices = role_model_choices(state);
    let mut options = Vec::with_capacity(ROLE_MODEL_OPTIONS.len());
    for (config_id, label, role) in ROLE_MODEL_OPTIONS {
        let current = state
            .agent_model_overrides
            .get(role)
            .map(String::as_str)
            .unwrap_or(ROLE_MODEL_DEFAULT_VALUE);
        let mut select_options = vec![json!({
            "value": ROLE_MODEL_DEFAULT_VALUE,
            "name": "Configured default",
            "description": "Use the configured default for this role",
        })];
        select_options.extend(choices.iter().map(|(value, description)| {
            let mut option = json!({ "value": value, "name": value });
            if !description.is_empty() {
                option["description"] = json!(description);
            }
            option
        }));
        if current != ROLE_MODEL_DEFAULT_VALUE && !choices.iter().any(|(value, _)| value == current)
        {
            let description = if current == "inherit" {
                "Inherit the coordinator's model"
            } else {
                "Not in the current provider catalog"
            };
            select_options.push(json!({
                "value": current,
                "name": current,
                "description": description,
            }));
        }
        options.push(json!({
            "type": "select",
            "id": config_id,
            "name": label,
            "category": "model_config",
            "currentValue": current,
            "options": select_options,
        }));
    }
    options
}

impl SessionUiState {
    /// Apply a successful daemon `agent_models_changed` event. The daemon is
    /// authoritative: it reports the complete override map, so a cleared role
    /// disappears from `configOptions` rather than keeping a stale value.
    pub(super) fn apply_agent_models_changed(
        &mut self,
        overrides: std::collections::BTreeMap<String, String>,
    ) {
        self.agent_model_overrides = overrides;
    }

    /// Adopt a daemon model catalog reply (`GetModelCatalog`). An absent or
    /// empty field means the daemon had nothing to report, so the value the
    /// earlier `History` supplied is kept rather than wiped.
    pub(super) fn apply_model_catalog(
        &mut self,
        provider_name: Option<String>,
        provider_model: Option<String>,
        available_models: Vec<String>,
        available_model_routes: Vec<crate::provider::ModelRoute>,
    ) {
        if provider_name.is_some() {
            self.provider_name = provider_name;
        }
        if provider_model.is_some() {
            self.model = provider_model;
        }
        if !available_models.is_empty() {
            self.available_models = available_models;
        }
        if !available_model_routes.is_empty() {
            self.available_model_routes = available_model_routes;
        }
    }

    /// Apply a successful daemon `model_changed` event. The event's
    /// `reasoning_effort` is authoritative: a switch can clear an effort the
    /// new model does not advertise, and `null` means "no explicit effort", so
    /// the previous model's effort must not linger in `configOptions`.
    ///
    /// The credential and OAuth account are authoritative in the same way and
    /// for a sharper reason: after a switch from `openai-oauth:...` to
    /// `openai-api:...` the daemon reports `ApiKey` and no account label. A
    /// stale pair here would qualify every worker-role choice with the account
    /// the session just left, charging the subscription instead of the API key.
    /// So an absent value clears, unlike a `History` snapshot field.
    pub(super) fn apply_model_changed(
        &mut self,
        model: String,
        provider_name: Option<String>,
        reasoning_effort: Option<String>,
        resolved_credential: Option<crate::provider::ResolvedCredential>,
        oauth_account_label: Option<String>,
    ) {
        self.model = Some(model);
        if provider_name.is_some() {
            self.provider_name = provider_name;
        }
        self.reasoning_effort = reasoning_effort;
        self.resolved_credential = resolved_credential;
        self.oauth_account_label = oauth_account_label;
    }
}

#[cfg(test)]
#[path = "effort_tests.rs"]
mod effort_tests;
