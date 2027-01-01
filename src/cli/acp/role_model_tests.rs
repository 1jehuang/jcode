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
    };
    assert!(
        role_model_options(&state).is_empty(),
        "without a catalog there is nothing to choose from"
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
