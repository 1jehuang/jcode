//! Per-role worker model selection over ACP config options (#2626).
//!
//! The daemon already exposes session-scoped worker routing
//! (`Request::SetAgentModel`). These tests cover the ACP surface: the role
//! selectors themselves, the `default` entry that clears an override, and the
//! fact that a role option never steals the session's own model selector.

use super::*;

/// Bound every awaited step so a regression that stops replying fails the test
/// instead of hanging the suite.
async fn timed<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(5), future)
        .await
        .expect("timed out waiting for the ACP session")
}

fn role_option(state: &SessionUiState, config_id: &str) -> Value {
    session_config_options(state)
        .into_iter()
        .find(|option| option["id"] == config_id)
        .unwrap_or_else(|| panic!("{config_id} must be offered"))
}

fn role_state(overrides: &[(&str, &str)]) -> SessionUiState {
    SessionUiState {
        provider_name: Some("openai".to_string()),
        model: Some("gpt-5.2".to_string()),
        available_models: vec!["gpt-5.2".to_string(), "gpt-5.2-codex".to_string()],
        reasoning_effort: Some("high".to_string()),
        agent_model_overrides: overrides
            .iter()
            .map(|(role, model)| (role.to_string(), model.to_string()))
            .collect(),
        ..SessionUiState::default()
    }
}

/// A route the daemon reports for one catalog entry.
fn route(
    model: &str,
    provider: &str,
    api_method: &str,
    detail: &str,
) -> crate::provider::ModelRoute {
    unavailable_route(model, provider, api_method, detail, true)
}

fn unavailable_route(
    model: &str,
    provider: &str,
    api_method: &str,
    detail: &str,
    available: bool,
) -> crate::provider::ModelRoute {
    crate::provider::ModelRoute {
        model: model.to_string(),
        provider: provider.to_string(),
        api_method: api_method.to_string(),
        available,
        detail: detail.to_string(),
        usage: None,
        cheapness: None,
    }
}

#[test]
fn role_model_options_are_offered_beside_the_model_selector() {
    let state = role_state(&[]);
    let options = session_config_options(&state);
    for (config_id, label, _) in ROLE_MODEL_OPTIONS {
        let option = options
            .iter()
            .find(|option| option["id"] == config_id)
            .unwrap_or_else(|| panic!("{config_id} must be present"));
        assert_eq!(option["type"], "select");
        assert_eq!(option["name"], label);
        assert_eq!(
            option["currentValue"], ROLE_MODEL_DEFAULT_VALUE,
            "no stored override reports the default entry"
        );
    }
}

/// A role option must not be reachable through the `model` category. ACP
/// clients resolve the session model by category, and one shipping client keeps
/// the last option matching `category == "model"`, so a role option there would
/// silently hijack the session's own model selection.
#[test]
fn role_model_options_never_claim_the_model_category() {
    let state = role_state(&[("swarm", "gpt-5.2-codex")]);
    let options = session_config_options(&state);
    let model_category: Vec<&str> = options
        .iter()
        .filter(|option| option["category"] == "model")
        .map(|option| option["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        model_category,
        vec![CONFIG_ID_MODEL],
        "only the session model selector may use the model category"
    );
    for (config_id, _, _) in ROLE_MODEL_OPTIONS {
        assert_eq!(role_option(&state, config_id)["category"], "model_config");
    }
}

#[test]
fn stored_role_override_is_the_current_value_and_listed_once() {
    let state = role_state(&[("swarm", "gpt-5.2-codex")]);
    let swarm = role_option(&state, "swarm_model");
    assert_eq!(swarm["currentValue"], "gpt-5.2-codex");
    let values: Vec<&str> = swarm["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["value"].as_str().unwrap())
        .collect();
    assert_eq!(
        values,
        vec![ROLE_MODEL_DEFAULT_VALUE, "gpt-5.2", "gpt-5.2-codex"],
        "the default entry comes first and a catalog model appears once"
    );
}

/// `inherit` and a model the provider dropped are both valid stored values, so
/// they must appear in the option list or ACP would report a `currentValue` the
/// host cannot render.
#[test]
fn stored_override_outside_the_catalog_stays_selectable() {
    let state = role_state(&[("memory", "inherit"), ("review", "retired-model")]);
    for (config_id, stored) in [
        ("memory_model", "inherit"),
        ("review_model", "retired-model"),
    ] {
        let option = role_option(&state, config_id);
        assert_eq!(option["currentValue"], stored);
        let values: Vec<&str> = option["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["value"].as_str().unwrap())
            .collect();
        assert!(
            values.contains(&stored),
            "{config_id} must offer its stored value {stored}: {values:?}"
        );
    }
}

#[test]
fn role_model_options_need_a_model_catalog() {
    let state = SessionUiState {
        provider_name: Some("openai".to_string()),
        model: Some("gpt-5.2".to_string()),
        available_models: Vec::new(),
        reasoning_effort: None,
        agent_model_overrides: [("swarm".to_string(), "gpt-5.2-codex".to_string())]
            .into_iter()
            .collect(),
        ..SessionUiState::default()
    };
    assert!(
        role_model_options(&state).is_empty(),
        "without a catalog there is nothing to choose from"
    );
}

/// A Copilot session choosing another `gpt-*` model for a worker must send the
/// provider-qualified spec, never the bare name: the daemon resolves a bare
/// name with its global provider heuristic and would spawn the worker on native
/// OpenAI instead of the session's Copilot account.
#[test]
fn role_choices_are_provider_qualified_from_the_session_identity() {
    let state = SessionUiState {
        provider_name: Some("Copilot".to_string()),
        model: Some("copilot:gpt-5.2".to_string()),
        available_models: vec!["gpt-5.2".to_string(), "gpt-5.2-codex".to_string()],
        ..SessionUiState::default()
    };
    let swarm = role_option(&state, "swarm_model");
    let values: Vec<&str> = swarm["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["value"].as_str().unwrap())
        .collect();
    assert_eq!(
        values,
        vec![
            ROLE_MODEL_DEFAULT_VALUE,
            "copilot:gpt-5.2",
            "copilot:gpt-5.2-codex"
        ],
        "a role value must pin the provider, exactly like the TUI picker's saved spec"
    );
}

/// A dual-auth session needs the credential mode in the spec too: `claude` and
/// `claude-api` bill different accounts.
#[test]
fn dual_auth_session_spec_carries_the_credential_mode() {
    let base = SessionUiState {
        provider_name: Some("Anthropic".to_string()),
        model: Some("claude-opus-4-6".to_string()),
        available_models: vec!["claude-opus-4-6".to_string()],
        ..SessionUiState::default()
    };
    // Without a reported credential mode the spec must stay bare rather than
    // guess an account the daemon never confirmed.
    assert_eq!(session_route_prefix(&base), None);

    let oauth = SessionUiState {
        resolved_credential: Some(crate::provider::ResolvedCredential::Oauth),
        ..base.clone()
    };
    assert_eq!(
        session_route_prefix(&oauth).as_deref(),
        Some("claude-oauth")
    );

    let api_key = SessionUiState {
        resolved_credential: Some(crate::provider::ResolvedCredential::ApiKey),
        ..base
    };
    assert_eq!(
        session_route_prefix(&api_key).as_deref(),
        Some("claude-api")
    );
}

/// The OAuth account the daemon reports is part of the spec: two accounts for
/// one model bill different subscriptions.
#[test]
fn session_spec_carries_the_reported_oauth_account() {
    let state = SessionUiState {
        provider_name: Some("Anthropic".to_string()),
        model: Some("claude-opus-4-6".to_string()),
        available_models: vec!["claude-opus-4-6".to_string()],
        resolved_credential: Some(crate::provider::ResolvedCredential::Oauth),
        oauth_account_label: Some("work".to_string()),
        ..SessionUiState::default()
    };
    assert_eq!(
        session_route_prefix(&state).as_deref(),
        Some("claude-oauth@work")
    );
    let values: Vec<String> = role_model_choices(&state)
        .into_iter()
        .map(|(value, _)| value)
        .collect();
    assert_eq!(
        values,
        vec!["claude-oauth@work:claude-opus-4-6".to_string()]
    );
}

/// An account label the router would reject must not leak into a spec the
/// daemon cannot route.
#[test]
fn unroutable_account_label_falls_back_to_the_plain_prefix() {
    let state = SessionUiState {
        provider_name: Some("Anthropic".to_string()),
        model: Some("claude-opus-4-6".to_string()),
        resolved_credential: Some(crate::provider::ResolvedCredential::Oauth),
        oauth_account_label: Some("bad:label".to_string()),
        ..SessionUiState::default()
    };
    assert_eq!(
        session_route_prefix(&state).as_deref(),
        Some("claude-oauth")
    );
}

/// `History` reports provider *display labels*, not machine keys. A Copilot
/// session therefore arrives as `GitHub Copilot`, and the qualification must
/// still happen: this is the shape the reported spawn bug was hit through.
#[test]
fn display_label_provider_names_are_still_qualified() {
    for (label, expected) in [
        ("GitHub Copilot", "copilot:gpt-5.2"),
        ("Copilot", "copilot:gpt-5.2"),
        ("Cursor", "cursor:gpt-5.2"),
        ("Antigravity", "antigravity:gpt-5.2"),
        ("Gemini", "gemini:gpt-5.2"),
        ("Bedrock", "bedrock:gpt-5.2"),
    ] {
        let state = SessionUiState {
            provider_name: Some(label.to_string()),
            model: Some("gpt-5.2".to_string()),
            available_models: vec!["gpt-5.2".to_string()],
            ..SessionUiState::default()
        };
        let values: Vec<String> = role_model_choices(&state)
            .into_iter()
            .map(|(value, _)| value)
            .collect();
        assert_eq!(values, vec![expected.to_string()], "provider label {label}");
    }
}

/// An unrecognized provider has nothing truthful to qualify with, so the bare
/// name stands instead of an invented prefix.
#[test]
fn unknown_provider_leaves_role_values_bare() {
    let state = SessionUiState {
        provider_name: Some("mystery".to_string()),
        model: Some("mystery-model".to_string()),
        available_models: vec!["mystery-model".to_string()],
        ..SessionUiState::default()
    };
    assert_eq!(session_route_prefix(&state), None);
    let values: Vec<String> = role_model_choices(&state)
        .into_iter()
        .map(|(value, _)| value)
        .collect();
    assert_eq!(values, vec!["mystery-model".to_string()]);
}

/// Route metadata wins when the daemon reported it: it is the exact route per
/// model, including accounts and per-model auth methods the session identity
/// cannot express.
#[test]
fn route_metadata_supplies_the_qualified_choices() {
    let state = SessionUiState {
        provider_name: Some("Copilot".to_string()),
        model: Some("copilot:gpt-5.2".to_string()),
        available_models: vec!["gpt-5.2".to_string(), "gpt-5.2-codex".to_string()],
        available_model_routes: vec![
            route("gpt-5.2", "Copilot", "copilot", ""),
            route("gpt-5.2-codex", "Copilot", "copilot", ""),
        ],
        ..SessionUiState::default()
    };
    let swarm = role_option(&state, "swarm_model");
    let values: Vec<&str> = swarm["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["value"].as_str().unwrap())
        .collect();
    assert_eq!(
        values,
        vec![
            ROLE_MODEL_DEFAULT_VALUE,
            "copilot:gpt-5.2",
            "copilot:gpt-5.2-codex"
        ]
    );
}

/// The stored override the daemon echoes back is qualified, so it must be
/// reported as the current value and appear in the choices only once.
#[test]
fn qualified_role_override_is_current_and_listed_once() {
    let state = SessionUiState {
        provider_name: Some("Copilot".to_string()),
        model: Some("copilot:gpt-5.2".to_string()),
        available_models: vec!["gpt-5.2".to_string(), "gpt-5.2-codex".to_string()],
        available_model_routes: vec![
            route("gpt-5.2", "Copilot", "copilot", ""),
            route("gpt-5.2-codex", "Copilot", "copilot", ""),
        ],
        agent_model_overrides: [("swarm".to_string(), "copilot:gpt-5.2-codex".to_string())]
            .into_iter()
            .collect(),
        ..SessionUiState::default()
    };
    let swarm = role_option(&state, "swarm_model");
    assert_eq!(swarm["currentValue"], "copilot:gpt-5.2-codex");
    let values: Vec<&str> = swarm["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["value"].as_str().unwrap())
        .collect();
    assert_eq!(
        values,
        vec![
            ROLE_MODEL_DEFAULT_VALUE,
            "copilot:gpt-5.2",
            "copilot:gpt-5.2-codex"
        ],
        "a qualified override is a catalog choice, not an extra stale entry"
    );
}

/// Two routes for one model (two OAuth accounts, or OAuth and API key) are two
/// distinct worker choices: they bill different accounts.
#[test]
fn routes_that_differ_only_by_account_stay_distinct_choices() {
    let state = SessionUiState {
        provider_name: Some("Anthropic".to_string()),
        model: Some("claude-oauth@work:claude-opus-4-6".to_string()),
        available_models: vec!["claude-opus-4-6".to_string()],
        available_model_routes: vec![
            route("claude-opus-4-6", "Anthropic", "claude-oauth@work", ""),
            route("claude-opus-4-6", "Anthropic", "claude-oauth@personal", ""),
            route("claude-opus-4-6", "Anthropic", "claude-api", ""),
        ],
        ..SessionUiState::default()
    };
    let values: Vec<String> = role_model_choices(&state)
        .into_iter()
        .map(|(value, _)| value)
        .collect();
    assert_eq!(
        values,
        vec![
            "claude-oauth@work:claude-opus-4-6".to_string(),
            "claude-oauth@personal:claude-opus-4-6".to_string(),
            "claude-api:claude-opus-4-6".to_string(),
        ]
    );
}

/// A catalog name that already carries a routing separator is left as reported:
/// re-prefixing it would change the route it was resolved from.
#[test]
fn already_qualified_catalog_names_are_not_re_prefixed() {
    for name in ["copilot:gpt-5.2-codex", "openai/gpt-5.2@OpenAI"] {
        let state = SessionUiState {
            provider_name: Some("GitHub Copilot".to_string()),
            model: Some("copilot:gpt-5.2".to_string()),
            available_models: vec![name.to_string()],
            ..SessionUiState::default()
        };
        let values: Vec<String> = role_model_choices(&state)
            .into_iter()
            .map(|(value, _)| value)
            .collect();
        assert_eq!(values, vec![name.to_string()]);
    }
}

/// Route metadata alone is enough to build the selectors: the daemon's catalog
/// reply can carry routes while `History` carried the names, and vice versa.
#[test]
fn role_options_need_only_one_catalog_source() {
    let state = SessionUiState {
        provider_name: Some("Copilot".to_string()),
        model: Some("copilot:gpt-5.2".to_string()),
        available_models: Vec::new(),
        available_model_routes: vec![route("gpt-5.2", "Copilot", "copilot", "")],
        ..SessionUiState::default()
    };
    let swarm = role_option(&state, "swarm_model");
    let values: Vec<&str> = swarm["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["value"].as_str().unwrap())
        .collect();
    assert_eq!(values, vec![ROLE_MODEL_DEFAULT_VALUE, "copilot:gpt-5.2"]);
}

/// A catalog reply that reports nothing must not erase the model state the
/// earlier `History` supplied.
#[test]
fn empty_catalog_reply_keeps_previous_model_state() {
    let mut state = SessionUiState {
        provider_name: Some("Copilot".to_string()),
        model: Some("copilot:gpt-5.2".to_string()),
        available_models: vec!["gpt-5.2".to_string()],
        available_model_routes: vec![route("gpt-5.2", "Copilot", "copilot", "")],
        ..SessionUiState::default()
    };
    state.apply_model_catalog(None, None, Vec::new(), Vec::new());
    assert_eq!(state.provider_name.as_deref(), Some("Copilot"));
    assert_eq!(state.model.as_deref(), Some("copilot:gpt-5.2"));
    assert_eq!(state.available_models, vec!["gpt-5.2".to_string()]);
    assert_eq!(state.available_model_routes.len(), 1);
}

/// A route the daemon marks unavailable cannot run a worker, and the catalog
/// uses unavailable entries as placeholders for providers that are not
/// configured. Offering one would let the host save an override that only fails
/// once the worker starts.
#[test]
fn unavailable_routes_and_placeholders_are_not_offered() {
    let state = SessionUiState {
        provider_name: Some("OpenRouter".to_string()),
        model: Some("openrouter:openai/gpt-5.2".to_string()),
        available_model_routes: vec![
            route("openai/gpt-5.2", "OpenAI", "openrouter", ""),
            unavailable_route(
                "openrouter models",
                "—",
                "openrouter",
                "OPENROUTER_API_KEY not set",
                false,
            ),
            unavailable_route(
                "copilot models",
                "Copilot",
                "copilot",
                "not initialized yet",
                false,
            ),
            // An available flag alone is not enough: a placeholder name that was
            // reported available is still not a model id.
            route("copilot models", "Copilot", "copilot", ""),
        ],
        ..SessionUiState::default()
    };
    let values: Vec<String> = role_model_choices(&state)
        .into_iter()
        .map(|(value, _)| value)
        .collect();
    assert_eq!(values, vec!["openai/gpt-5.2@OpenAI".to_string()]);
}

/// The names-only path carries the same filter: a bare catalog can hold a
/// loading placeholder before the real list arrives.
#[test]
fn placeholder_catalog_names_are_not_offered() {
    let state = SessionUiState {
        provider_name: Some("GitHub Copilot".to_string()),
        model: Some("copilot:gpt-5.2".to_string()),
        available_models: vec![
            "copilot models".to_string(),
            "gpt-5.2".to_string(),
            "loading models…".to_string(),
        ],
        ..SessionUiState::default()
    };
    let values: Vec<String> = role_model_choices(&state)
        .into_iter()
        .map(|(value, _)| value)
        .collect();
    assert_eq!(values, vec!["copilot:gpt-5.2".to_string()]);
}

/// A switch from OAuth to the API key changes which account a worker is billed
/// to, so the event's credential replaces the one `History` reported. An absent
/// account label clears the old one instead of pinning the account just left.
#[test]
fn model_changed_replaces_the_credential_and_clears_a_stale_account() {
    let mut state = SessionUiState {
        provider_name: Some("Anthropic".to_string()),
        model: Some("claude-oauth@work:claude-opus-4-6".to_string()),
        available_models: vec!["claude-opus-4-6".to_string()],
        resolved_credential: Some(crate::provider::ResolvedCredential::Oauth),
        oauth_account_label: Some("work".to_string()),
        ..SessionUiState::default()
    };
    assert_eq!(
        session_route_prefix(&state).as_deref(),
        Some("claude-oauth@work")
    );

    state.apply_model_changed(
        "claude-api:claude-opus-4-6".to_string(),
        Some("Anthropic".to_string()),
        None,
        Some(crate::provider::ResolvedCredential::ApiKey),
        None,
    );
    assert_eq!(session_route_prefix(&state).as_deref(), Some("claude-api"));
    let values: Vec<String> = role_model_choices(&state)
        .into_iter()
        .map(|(value, _)| value)
        .collect();
    assert_eq!(values, vec!["claude-api:claude-opus-4-6".to_string()]);
}

/// Switching between two accounts of the same provider replaces the label too,
/// rather than keeping the account the old model used.
#[test]
fn model_changed_replaces_the_account_label() {
    let mut state = SessionUiState {
        provider_name: Some("Anthropic".to_string()),
        model: Some("claude-oauth@work:claude-opus-4-6".to_string()),
        resolved_credential: Some(crate::provider::ResolvedCredential::Oauth),
        oauth_account_label: Some("work".to_string()),
        ..SessionUiState::default()
    };
    state.apply_model_changed(
        "claude-oauth@personal:claude-opus-4-6".to_string(),
        Some("Anthropic".to_string()),
        None,
        Some(crate::provider::ResolvedCredential::Oauth),
        Some("personal".to_string()),
    );
    assert_eq!(
        session_route_prefix(&state).as_deref(),
        Some("claude-oauth@personal")
    );
}

#[test]
fn config_ids_map_to_daemon_roles_without_colliding() {
    for (config_id, _, role) in ROLE_MODEL_OPTIONS {
        assert_eq!(role_for_config_id(config_id), Some(role));
        assert_ne!(config_id, CONFIG_ID_MODEL);
        assert_ne!(config_id, CONFIG_ID_EFFORT);
    }
    assert_eq!(role_for_config_id(CONFIG_ID_MODEL), None);
    assert_eq!(role_for_config_id(CONFIG_ID_EFFORT), None);
    assert_eq!(role_for_config_id("nonsense"), None);
}

/// The daemon's override map is authoritative. A role the user cleared must
/// stop being reported as the current value rather than keeping a stale one.
#[test]
fn cleared_role_override_falls_back_to_the_default_entry() {
    let mut state = role_state(&[("swarm", "gpt-5.2-codex")]);
    assert_eq!(
        role_option(&state, "swarm_model")["currentValue"],
        "gpt-5.2-codex"
    );

    state.apply_agent_models_changed(std::collections::BTreeMap::new());
    assert_eq!(
        role_option(&state, "swarm_model")["currentValue"],
        ROLE_MODEL_DEFAULT_VALUE
    );
}

#[test]
fn agent_models_changed_replaces_the_whole_map() {
    let mut state = role_state(&[]);
    state.apply_agent_models_changed(
        [("judge".to_string(), "gpt-5.2-codex".to_string())]
            .into_iter()
            .collect(),
    );
    assert_eq!(
        role_option(&state, "judge_model")["currentValue"],
        "gpt-5.2-codex"
    );
    assert_eq!(
        role_option(&state, "swarm_model")["currentValue"],
        ROLE_MODEL_DEFAULT_VALUE
    );
}

/// `default` is the wire value that clears a role override; every other value
/// is stored verbatim. The sentinel must never be stored as a model.
#[test]
fn default_entry_clears_and_any_other_value_stores() {
    let model_for = |value: &str| (value != ROLE_MODEL_DEFAULT_VALUE).then(|| value.to_string());
    assert_eq!(model_for(ROLE_MODEL_DEFAULT_VALUE), None);
    assert_eq!(model_for("gpt-5.2-codex").as_deref(), Some("gpt-5.2-codex"));
    assert_eq!(model_for("inherit").as_deref(), Some("inherit"));
}

/// Reads one newline-delimited JSON request the daemon end of the socket would
/// receive. `DaemonSession::reader` is the reply direction, so the request has
/// to be read from the far side.
async fn next_wire_request(server_reader: &mut BufReader<ReadHalf>) -> Value {
    let mut line = String::new();
    let read = server_reader.read_line(&mut line).await.unwrap();
    assert!(read > 0, "ACP wrote no request to the daemon");
    serde_json::from_str(line.trim_end()).unwrap()
}

async fn reply_agent_models_changed(
    server_writer: &mut WriteHalf,
    request: &Value,
    overrides: Value,
) {
    let id = request["id"].as_u64().expect("request has an id");
    server_writer
        .write_all(
            format!(
                "{}\n",
                json!({
                    "type": "agent_models_changed",
                    "id": id,
                    "session_id": "s1",
                    "overrides": overrides,
                })
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    server_writer.flush().await.unwrap();
}

/// A role change must put `set_agent_model` on the wire with the role as the
/// target, scoped to this session, and must adopt the daemon's authoritative
/// override map when `agent_models_changed` comes back.
#[cfg(unix)]
#[tokio::test]
async fn role_option_change_sends_set_agent_model_and_adopts_the_reply() {
    let (client, server) = tokio::net::UnixStream::pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(DaemonSession::new("s1".to_string(), reader, writer, 1));
    *session.ui_state.lock().await = SessionUiState {
        provider_name: Some("openai".to_string()),
        model: Some("gpt-5.2".to_string()),
        available_models: vec!["gpt-5.2".to_string(), "gpt-5.2-codex".to_string()],
        reasoning_effort: None,
        agent_model_overrides: std::collections::BTreeMap::new(),
        ..SessionUiState::default()
    };
    let (server_reader, mut server_writer) = server.into_split();
    let mut server_reader = BufReader::new(server_reader);

    let apply = tokio::spawn({
        let session = Arc::clone(&session);
        async move { apply_config_option(&session, "swarm_model", "gpt-5.2-codex").await }
    });

    let request = timed(next_wire_request(&mut server_reader)).await;
    assert_eq!(request["type"], "set_agent_model");
    assert_eq!(request["target"], "swarm");
    assert_eq!(request["model"], "gpt-5.2-codex");
    assert!(
        !request["global"].as_bool().unwrap_or(false),
        "an ACP client changes this session only, never the server default"
    );

    reply_agent_models_changed(
        &mut server_writer,
        &request,
        json!({"swarm": "gpt-5.2-codex"}),
    )
    .await;

    timed(apply)
        .await
        .expect("apply task should finish")
        .expect("role switch succeeds");
    let state = session.ui_state.lock().await.clone();
    assert_eq!(
        role_option(&state, "swarm_model")["currentValue"],
        "gpt-5.2-codex"
    );
}

/// The `default` entry clears the role override instead of storing the
/// sentinel as a model name.
#[cfg(unix)]
#[tokio::test]
async fn default_entry_clears_the_role_override_on_the_wire() {
    let (client, server) = tokio::net::UnixStream::pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(DaemonSession::new("s1".to_string(), reader, writer, 1));
    *session.ui_state.lock().await = SessionUiState {
        provider_name: Some("openai".to_string()),
        model: Some("gpt-5.2".to_string()),
        available_models: vec!["gpt-5.2".to_string()],
        reasoning_effort: None,
        agent_model_overrides: [("swarm".to_string(), "gpt-5.2-codex".to_string())]
            .into_iter()
            .collect(),
        ..SessionUiState::default()
    };
    let (server_reader, mut server_writer) = server.into_split();
    let mut server_reader = BufReader::new(server_reader);

    let apply = tokio::spawn({
        let session = Arc::clone(&session);
        async move { apply_config_option(&session, "swarm_model", ROLE_MODEL_DEFAULT_VALUE).await }
    });

    let request = timed(next_wire_request(&mut server_reader)).await;
    assert_eq!(request["type"], "set_agent_model");
    assert_eq!(request["target"], "swarm");
    assert!(
        request.get("model").is_none() || request["model"].is_null(),
        "clearing must omit the model, not send the `default` sentinel: {request}"
    );

    reply_agent_models_changed(&mut server_writer, &request, json!({})).await;

    timed(apply)
        .await
        .expect("apply task should finish")
        .expect("clearing a role override succeeds");
    let state = session.ui_state.lock().await.clone();
    assert_eq!(
        role_option(&state, "swarm_model")["currentValue"],
        ROLE_MODEL_DEFAULT_VALUE
    );
}
