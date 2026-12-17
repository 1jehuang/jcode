//! ACP model and reasoning effort configuration presentation.

use super::*;

pub(super) const CONFIG_ID_MODEL: &str = "model";
pub(super) const CONFIG_ID_EFFORT: &str = "reasoning_effort";

pub(super) fn acp_available_commands() -> Vec<Value> {
    vec![
        json!({
            "type": "command",
            "name": "model",
            "description": "Switch the model for this session, or show the current model",
            "input": { "hint": "model id (optional)" },
        }),
        json!({
            "type": "command",
            "name": "models",
            "description": "List models available from the active provider",
        }),
        json!({
            "type": "command",
            "name": "effort",
            "description": "Set reasoning effort, or show the current effort",
            "input": { "hint": "none|minimal|low|medium|high|xhigh|max (optional)" },
        }),
        json!({
            "type": "command",
            "name": "poke",
            "description": "Control the auto-continuation loop: on/off/status/continue/pause. Bare /poke restarts it and continues now.",
            "input": { "type": "text", "hint": "on|off|status|continue|pause (optional)" },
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
}

/// Model catalog summary carried under the model option's `_meta`, so the
/// `session/new` result stays inside the spec's root keys. Nothing is lost:
/// `_meta` is the spec's channel for exactly this kind of custom data.
pub(super) fn session_models_meta(state: &SessionUiState) -> Option<Value> {
    let current = state.model.as_deref()?;
    let mut models = state.available_models.clone();
    if !models.iter().any(|candidate| candidate == current) {
        models.insert(0, current.to_string());
    }
    Some(json!({
        "com.jcode/models": {
            "availableModels": models
                .into_iter()
                .map(|model| json!({ "modelId": model, "name": model }))
                .collect::<Vec<_>>(),
            "currentModelId": current,
        }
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
        let mut option = json!({
            "type": "select",
            "id": CONFIG_ID_MODEL,
            "name": "Model",
            "category": "model",
            "currentValue": model,
            "options": select_options,
        });
        if let Some(meta) = session_models_meta(state) {
            option["_meta"] = meta;
        }
        options.push(option);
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

    options
}

impl SessionUiState {
    /// Apply a successful daemon `model_changed` event. The event's
    /// `reasoning_effort` is authoritative: a switch can clear an effort the
    /// new model does not advertise, and `null` means "no explicit effort", so
    /// the previous model's effort must not linger in `configOptions`.
    pub(super) fn apply_model_changed(
        &mut self,
        model: String,
        provider_name: Option<String>,
        reasoning_effort: Option<String>,
    ) {
        self.model = Some(model);
        if provider_name.is_some() {
            self.provider_name = provider_name;
        }
        self.reasoning_effort = reasoning_effort;
    }
}

#[cfg(test)]
#[path = "effort_tests.rs"]
mod effort_tests;

pub(super) fn initialize_result(_params: &Value, profile: AcpProfile) -> Value {
    // We only speak exactly ACP_PROTOCOL_VERSION; the response pins to our
    // version regardless of the `protocolVersion` the client requested.
    let protocol_version = ACP_PROTOCOL_VERSION;
    let mut agent_capabilities = json!({
        "loadSession": true,
        "promptCapabilities": {
            "image": true,
            "audio": false,
            "embeddedContext": true,
        },
        "mcpCapabilities": {
            "http": false,
            "sse": false,
        },
        "sessionCapabilities": {
            "close": {},
            "list": {},
            "resume": {},
            // session/fork is a jcode extension, not stable v1; the root
            // capability namespace is reserved, so it is advertised under the
            // _meta extension key for jcode-aware hosts.
            "_meta": { "com.jcode/fork": {} },
        }
    });

    if profile.is_extended()
        && let Some(object) = agent_capabilities.as_object_mut()
    {
        object.insert(
            "_meta".to_string(),
            json!({
                "jcode": {
                    "profile": profile.as_str(),
                    "extensions": ["raw_server_event"]
                }
            }),
        );
    }

    json!({
        "protocolVersion": protocol_version,
        "agentCapabilities": agent_capabilities,
        "agentInfo": {
            "name": "jcode",
            "title": "Jcode",
            "version": jcode_build_meta::pkg_version(),
        },
        "authMethods": [],
    })
}
