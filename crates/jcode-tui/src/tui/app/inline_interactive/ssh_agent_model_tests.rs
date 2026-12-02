use crate::protocol::{Request, ServerEvent};
use crate::tui::app::App;
use crate::tui::backend::RemoteConnection;
use crate::tui::{AgentModelTarget, PickerAction, TuiState as _};
use crossterm::event::{KeyCode, KeyModifiers};
use tokio::io::AsyncBufReadExt;

fn remote_app() -> App {
    let mut app = crate::tui::app::tests::create_test_app();
    app.is_remote = true;
    app.remote_startup_phase = None;
    app.remote_session_id = Some("ssh-agent-session".into());
    app.remote_provider_name = Some("OpenAI".into());
    app.remote_provider_model = Some("future-agent-707".into());
    app.remote_available_entries = vec!["future-agent-707".into()];
    app.remote_model_options = vec![crate::provider::ModelRoute {
        model: "future-agent-707".into(),
        provider: "OpenAI".into(),
        api_method: "openai-api".into(),
        available: true,
        detail: "remote-only route".into(),
        usage: None,
        cheapness: None,
    }];
    app.session
        .agent_model_overrides
        .insert("review".into(), "server-review-only".into());
    app
}

fn laptop_settings() -> (std::path::PathBuf, Vec<u8>) {
    // Both roots stay inside the house helper's disposable child-process home.
    let home = std::env::var_os("JCODE_HOME").unwrap();
    crate::env::set_var("JCODE_GLOBAL_HOME", &home);
    let path = std::path::PathBuf::from(home).join("config.toml");
    let bytes = b"[autoreview]\nmodel = \"laptop-review-only\"\n[agents]\nswarm_model = \"laptop-swarm-only\"\n";
    std::fs::write(&path, bytes).unwrap();
    (path, bytes.to_vec())
}

#[test]
fn ssh_agents_target_list_uses_server_state_and_keeps_scope_controls() {
    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "ssh_agents_target_list_uses_server_state_and_keeps_scope_controls",
    ) {
        return;
    }
    let (path, before) = laptop_settings();
    let mut app = remote_app();
    app.open_agents_picker();
    let picker = app
        .inline_interactive_state
        .as_ref()
        .expect("SSH agent targets");
    let review = picker
        .entries
        .iter()
        .find(|entry| {
            matches!(
                entry.action,
                PickerAction::AgentTarget(AgentModelTarget::Review)
            )
        })
        .unwrap();
    assert_eq!(review.options[0].provider, "server-review-only");
    let text = format!("{:?}", picker.entries);
    assert!(!text.contains("laptop-review-only"));
    assert!(!text.contains("laptop-swarm-only"));
    app.handle_inline_interactive_key(KeyCode::Char('g'), KeyModifiers::CONTROL)
        .unwrap();
    assert!(app.agent_models_global_scope);
    let text = format!(
        "{:?}",
        app.inline_interactive_state.as_ref().unwrap().entries
    );
    assert!(
        !text.contains("server-review-only"),
        "session override is not the global setting"
    );
    assert!(text.contains("server default"));
    assert!(!text.contains("laptop-review-only"));
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn ssh_agents_connected_command_routes_both_scopes_and_preserves_local_config() {
    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "ssh_agents_connected_command_routes_both_scopes_and_preserves_local_config",
    ) {
        return;
    }
    let (path, before) = laptop_settings();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for global in [false, true] {
        for choice in ["default", "inherit coordinator", "future-agent-707"] {
            let mut app = remote_app();
            runtime.block_on(async {
                let mut remote = RemoteConnection::dummy();
                let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
                app.input = if global {
                    "/agents global review"
                } else {
                    "/agents review"
                }
                .into();
                app.cursor_pos = app.input.len();
                app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                    .await
                    .unwrap();
                let picker = app
                    .inline_interactive_state
                    .as_mut()
                    .expect("wire-backed SSH agent picker");
                let index = picker
                    .entries
                    .iter()
                    .position(|entry| {
                        if choice == "default" {
                            matches!(
                                entry.action,
                                PickerAction::AgentModelChoice {
                                    clear_override: true,
                                    ..
                                }
                            )
                        } else {
                            entry.name == choice
                        }
                    })
                    .unwrap();
                picker.selected = picker
                    .filtered
                    .iter()
                    .position(|&item| item == index)
                    .unwrap();
                app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                    .await
                    .unwrap();
                let mut line = String::new();
                tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    reader.read_line(&mut line),
                )
                .await
                .unwrap()
                .unwrap();
                let Request::SetAgentModel {
                    id,
                    target,
                    model,
                    global: sent_global,
                } = serde_json::from_str::<Request>(&line).unwrap()
                else {
                    panic!("expected agent request, got {line}");
                };
                assert_eq!(target, "review");
                assert_eq!(sent_global, global);
                match choice {
                    "default" => assert_eq!(model, None),
                    "inherit coordinator" => assert_eq!(model.as_deref(), Some("inherit")),
                    _ => assert_eq!(model.as_deref(), Some("openai-api:future-agent-707")),
                }
                assert_eq!(std::fs::read(&path).unwrap(), before);
                app.handle_server_event(ServerEvent::Ack { id }, &mut remote);
                assert_eq!(app.pending_agent_model_request_id, Some(id));
                app.handle_server_event(
                    ServerEvent::AgentModelsChanged {
                        id,
                        session_id: "ssh-agent-session".into(),
                        overrides: [("review".into(), "confirmed-server-model".into())].into(),
                    },
                    &mut remote,
                );
                assert_eq!(app.pending_agent_model_request_id, None);
                assert_eq!(
                    app.session.agent_model_overrides["review"],
                    "confirmed-server-model"
                );
                assert_eq!(std::fs::read(&path).unwrap(), before);
            });
        }
    }
}
