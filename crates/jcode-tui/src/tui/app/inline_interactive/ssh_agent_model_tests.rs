use crate::protocol::{Request, ServerEvent};
use crate::tui::app::App;
use crate::tui::backend::RemoteConnection;
use crate::tui::{AgentModelTarget, PickerAction};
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
    let mut second = app.remote_model_options[0].clone();
    second.model = "alternate-agent-708".into();
    app.remote_available_entries.push(second.model.clone());
    app.remote_model_options.push(second);
    app.session
        .agent_model_overrides
        .insert("review".into(), "server-review-only".into());
    app
}

fn laptop_settings() -> (std::path::PathBuf, Vec<u8>) {
    // Both roots stay inside the house helper's disposable child-process home.
    let home = jcode_env::var_os("JCODE_HOME").unwrap();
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
                assert!(
                    app.inline_interactive_state.is_some(),
                    "picker missing: input={:?}, notice={:?}, messages={:?}",
                    app.input,
                    app.status_notice,
                    app.display_messages
                        .iter()
                        .map(|m| &m.content)
                        .collect::<Vec<_>>()
                );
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
                            super::super::helpers::model_entry_base_name(entry) == choice
                        }
                    })
                    .unwrap_or_else(|| {
                        panic!(
                            "missing {choice}: {:?}",
                            picker.entries.iter().map(|e| &e.name).collect::<Vec<_>>()
                        )
                    });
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

#[test]
fn ssh_agents_async_catalog_keeps_role_scope_and_filter_without_reopening_targets() {
    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "ssh_agents_async_catalog_keeps_role_scope_and_filter_without_reopening_targets",
    ) {
        return;
    }
    laptop_settings();
    for targets in [false, true] {
        let mut app = remote_app();
        app.agent_models_global_scope = true;
        app.open_agent_model_picker(AgentModelTarget::Review);
        let signature = app.model_picker_cache.as_ref().unwrap().signature.clone();
        let mut route = app.remote_model_options[0].clone();
        route.model = "future-agent-808".into();
        let (sender, receiver) = std::sync::mpsc::channel();
        app.start_model_picker_route_load_with(signature, std::time::Instant::now(), move || {
            receiver.recv().unwrap()
        });
        if targets {
            app.open_agents_picker();
        } else {
            app.inline_interactive_state.as_mut().unwrap().filter = "future".into();
        }
        sender.send(vec![route]).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while app.pending_model_picker_load.is_some() && std::time::Instant::now() < deadline {
            app.poll_model_picker_load();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(app.pending_model_picker_load.is_none());
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert!(app.agent_models_global_scope);
        if targets {
            assert!(
                picker
                    .entries
                    .iter()
                    .all(|e| matches!(e.action, PickerAction::AgentTarget(_)))
            );
        } else {
            assert_eq!(picker.filter, "future");
            assert!(
                picker
                    .entries
                    .iter()
                    .any(|e| super::super::helpers::model_entry_base_name(e) == "future-agent-808")
            );
            assert!(picker.entries.iter().all(|e| matches!(
                e.action,
                PickerAction::AgentModelChoice {
                    target: AgentModelTarget::Review,
                    ..
                }
            )));
            app.remote_model_options[0].model = "future-agent-909".into();
            app.invalidate_model_picker_cache();
            app.refresh_open_model_picker_after_catalog_update();
            let picker = app.inline_interactive_state.as_ref().unwrap();
            assert_eq!(picker.filter, "future");
            assert!(
                picker
                    .entries
                    .iter()
                    .any(|e| super::super::helpers::model_entry_base_name(e) == "future-agent-909")
            );
            assert!(picker.entries.iter().all(|e| matches!(
                e.action,
                PickerAction::AgentModelChoice {
                    target: AgentModelTarget::Review,
                    ..
                }
            )));
        }
    }
}

#[test]
fn ssh_agents_command_boundary_does_not_claim_similarly_named_skills() {
    let mut app = crate::tui::app::tests::create_test_app();
    for command in ["/agents-custom", "/agents_custom review", "/agents.md"] {
        assert!(!crate::tui::app::commands::handle_agents_command(
            &mut app, command
        ));
        assert!(app.inline_interactive_state.is_none());
    }
}

#[test]
fn ssh_agents_disabled_catalog_rows_never_send_model_updates() {
    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "ssh_agents_disabled_catalog_rows_never_send_model_updates",
    ) {
        return;
    }
    laptop_settings();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for loading in [false, true] {
        let mut app = remote_app();
        if loading {
            app.remote_model_options.clear();
            app.remote_available_entries.clear();
            app.set_remote_startup_phase(crate::tui::app::RemoteStartupPhase::LoadingSession);
        } else {
            app.remote_model_options[0].available = false;
        }
        app.open_agent_model_picker(AgentModelTarget::Review);
        let picker = app.inline_interactive_state.as_mut().unwrap();
        let index = picker
            .entries
            .iter()
            .position(|entry| {
                super::super::helpers::model_entry_base_name(entry) == "future-agent-707"
            })
            .unwrap();
        assert!(!picker.entries[index].options[0].available);
        picker.selected = picker.filtered.iter().position(|&i| i == index).unwrap();
        runtime.block_on(async {
            let mut remote = RemoteConnection::dummy();
            let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
            app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                .await
                .unwrap();
            let mut line = String::new();
            assert!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(25),
                    reader.read_line(&mut line)
                )
                .await
                .is_err(),
                "unexpected request: {line}"
            );
            assert_eq!(app.pending_agent_model_request_id, None);
        });
    }
}

#[test]
fn ssh_agents_opening_command_preserves_attached_images() {
    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "ssh_agents_opening_command_preserves_attached_images",
    ) {
        return;
    }
    laptop_settings();
    let mut app = remote_app();
    app.input = "/agents review".into();
    app.pending_images
        .push(("image/png".into(), "retained image payload".into()));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut remote = RemoteConnection::dummy();
        app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
            .await
            .unwrap();
        assert_eq!(
            app.pending_images,
            [(
                "image/png".to_string(),
                "retained image payload".to_string()
            )]
        );
        assert!(app.input.starts_with("/agents review"));
        assert!(app.inline_interactive_state.is_none());
        assert_eq!(app.pending_agent_model_request_id, None);
    });
}
