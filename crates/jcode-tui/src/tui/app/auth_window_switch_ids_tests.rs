use super::*;
use crate::protocol::ServerEvent;
use crate::tui::backend::RemoteConnection;

fn confirmed(id: u64, label: Option<&str>) -> ServerEvent {
    ServerEvent::ModelChanged {
        id,
        model: "gpt-5.4".into(),
        provider_name: Some("OpenAI".into()),
        context_window: None,
        error: None,
        resolved_credential: Some(jcode_provider_core::ResolvedCredential::Oauth),
        provider_oauth_email: None,
        provider_oauth_account_label: label.map(str::to_owned),
        reasoning_effort: None,
    }
}
#[test]
fn remote_switch_ids_follow_renames_preserve_newer_targets_and_surface_control_errors() {
    let _home = TestHome::new();
    let mut app = crate::tui::app::tests::create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("OpenAI".into());
    app.remote_provider_model = Some("gpt-5.4".into());
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
    app.remote_provider_oauth_account_label = Some("initial".into());
    app.is_processing = true;
    app.current_message_id = Some(999);
    app.input = "keep active draft".into();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut remote=RemoteConnection::dummy();
        let choose=|label:&str|AccountCommand::Switch { provider_id:"openai".into(),label:label.into() };
        crate::tui::app::auth::auth_account_commands::execute_account_command_remote(&mut app,choose("first"),&mut remote).await.unwrap();
        let first=app.account_controls.pending_switch.unwrap();
        crate::tui::app::auth::auth_account_commands::execute_account_command_remote(&mut app,choose("second"),&mut remote).await.unwrap();
        let second=app.account_controls.pending_switch.unwrap();
        assert_ne!(first,second);
        app.handle_server_event(confirmed(first,Some("renamed-first")),&mut remote);
        assert_eq!(app.account_controls.pending_switch,Some(second));
        assert!(matches!(app.pending_account_switch_target.as_ref(),Some(crate::tui::AccountPickerAction::Switch { label,.. }) if label=="second"));
        assert!(!remote.finish_runtime_command(first));
        app.handle_server_event(confirmed(second,Some("renamed-second")),&mut remote);
        assert!(app.account_controls.pending_switch.is_none());
        assert!(app.pending_account_switch_target.is_none(),"a renamed accepted target must not strand cycling on its old label");
        assert_eq!(app.remote_provider_oauth_account_label.as_deref(),Some("renamed-second"));
        assert!(!remote.finish_runtime_command(second));
        app.pending_automatic_failover_route = Some(crate::provider::RouteSelection {
            model: "gpt-5.4".into(), api_method: "openai-oauth@older-automatic-target".into(),
            runtime_key: jcode_provider_core::RuntimeKey::OpenAIOAuth,
            provider_label: "OpenAI".into(), detail: String::new(),
        });
        crate::tui::app::auth::auth_account_commands::execute_account_command_remote(&mut app,choose("second"),&mut remote).await.unwrap();
        let manual=app.account_controls.pending_switch.unwrap();
        app.handle_server_event(confirmed(manual,Some("renamed-second")),&mut remote);
        assert!(app.account_controls.pending_switch.is_none(), "a staged automatic route must not hide a successful manual account acknowledgement");
        assert!(app.pending_automatic_failover_route.is_none());
        crate::tui::app::auth::auth_account_commands::execute_account_command_remote(&mut app,choose("missing"),&mut remote).await.unwrap();
        let failed=app.account_controls.pending_switch.unwrap();
        app.handle_server_event(ServerEvent::Error { id:failed, message:"No saved account named missing".into(), retry_after_secs:None },&mut remote);
        assert!(app.account_controls.pending_switch.is_none());
        assert!(app.pending_account_switch_target.is_none());
        assert!(app.display_messages.last().unwrap().content.contains("No saved account"));
        assert_eq!(app.remote_provider_oauth_account_label.as_deref(),Some("renamed-second"));
        crate::tui::app::auth::auth_account_commands::execute_account_command_remote(&mut app,choose("unconfirmed"),&mut remote).await.unwrap();
        app.pending_automatic_failover_route=Some(crate::provider::RouteSelection {
            model:"gpt-5.4".into(), api_method:"openai-oauth@still-valid-automatic-target".into(),
            runtime_key:jcode_provider_core::RuntimeKey::OpenAIOAuth, provider_label:"OpenAI".into(), detail:String::new(),
        });
        let unconfirmed=app.account_controls.pending_switch.unwrap();
        app.handle_server_event(confirmed(unconfirmed,None),&mut remote);
        assert!(app.account_controls.pending_switch.is_none());
        assert_eq!(app.remote_provider_oauth_account_label.as_deref(),Some("renamed-second"));
        assert!(app.display_messages.last().unwrap().content.contains("did not confirm"));
        assert!(app.pending_automatic_failover_route.is_some(), "a rejected manual switch must preserve the older valid automatic choice");
        assert!(app.is_processing);
        assert_eq!(app.current_message_id,Some(999));
        assert_eq!(app.input,"keep active draft");
    });
}

#[test]
fn remote_manual_account_switch_disconnect_accepts_fresh_state_without_replay() {
    use crate::protocol::Request;
    use crate::tui::backend::RemoteRead;
    use tokio::io::AsyncBufReadExt;

    let _home = TestHome::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for applied_before_disconnect in [false, true] {
        let mut app = crate::tui::app::tests::create_test_app();
        runtime.block_on(async {
            app.is_remote = true;
            app.remote_session_id = Some("host-window".into());
            app.remote_provider_name = Some("OpenAI".into());
            app.remote_provider_model = Some("gpt-5.4".into());
            app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
            app.remote_provider_oauth_account_label = Some("initial".into());
            app.input = "keep draft".into();
            let choose = |label: &str| AccountCommand::Switch { provider_id: "openai".into(), label: label.into() };
            let mut remote = RemoteConnection::dummy();
            let peer = remote.take_dummy_peer().unwrap();
            let mut reader = tokio::io::BufReader::new(peer);
            crate::tui::app::auth::auth_account_commands::execute_account_command_remote(&mut app, choose("requested"), &mut remote).await.unwrap();
            let old_switch = app.account_controls.pending_switch.unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert!(matches!(serde_json::from_str::<Request>(&line).unwrap(), Request::SwitchOpenAiAccount { id, label } if id == old_switch && label == "requested"));
            app.request_window_accounts(&mut remote);
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let Request::RuntimeCommand { id: old_snapshot, .. } = serde_json::from_str(&line).unwrap() else { panic!("expected window snapshot request") };
            drop(reader);
            let disconnected = tokio::time::timeout(std::time::Duration::from_secs(2), remote.next_event()).await.unwrap();
            assert!(matches!(disconnected, RemoteRead::Disconnected(_)));
            let mut state = crate::tui::app::remote::RemoteRunState::default();
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
            crate::tui::app::remote::handle_remote_event(&mut app, &mut terminal, &mut remote, &mut state, disconnected).await.unwrap();
            assert!(app.account_controls.pending_switch.is_none());
            assert!(app.pending_account_switch_target.is_none());
            assert!(app.pending_account_picker_action.is_none());
            assert!(!app.claude_cli_selection_pending());
            assert_eq!(app.remote_provider_oauth_account_label.as_deref(), Some("initial"));
            assert_eq!(app.input, "keep draft");

            let mut reconnected = RemoteConnection::dummy();
            let peer = reconnected.take_dummy_peer().unwrap();
            let mut reader = tokio::io::BufReader::new(peer);
            app.request_window_accounts(&mut reconnected);
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let Request::RuntimeCommand { id: fresh_snapshot, command, args } = serde_json::from_str(&line).unwrap() else { panic!("reconnect must request state, not replay a switch") };
            assert_eq!(command, "ssh_account");
            assert_eq!(args, ["window"]);
            assert_ne!(fresh_snapshot, old_snapshot);
            let current = if applied_before_disconnect { "requested" } else { "initial" };
            let snapshot = crate::provider::account_routes::AccountWindowSnapshot {
                session_id: "host-window".into(), model: "gpt-5.4".into(), provider: "OpenAI".into(),
                credential: Some(jcode_provider_core::ResolvedCredential::Oauth), active_label: Some(current.into()),
                route_api_method: Some(format!("openai-oauth@{current}")), provider_key: Some("openai-oauth".into()), accounts: Default::default(),
            };
            let data = serde_json::json!({"account_window": snapshot});
            assert!(!app.apply_window_accounts(old_snapshot, Some(&data)), "old connection snapshot cannot apply");
            assert!(app.apply_window_accounts(fresh_snapshot, Some(&data)));
            assert_eq!(app.remote_provider_oauth_account_label.as_deref(), Some(current));
            assert!(!app.claude_cli_selection_pending());
            crate::tui::app::auth::auth_account_commands::execute_account_command_remote(&mut app, choose("new-choice"), &mut reconnected).await.unwrap();
            let new_switch = app.account_controls.pending_switch.unwrap();
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert!(matches!(serde_json::from_str::<Request>(&line).unwrap(), Request::SwitchOpenAiAccount { id, label } if id == new_switch && label == "new-choice"));
            assert!(!app.finish_account_switch(old_switch), "old acknowledgement cannot finish the new selection");
            assert_eq!(app.account_controls.pending_switch, Some(new_switch));
            app.handle_server_event(confirmed(new_switch, Some("new-choice")), &mut reconnected);
            assert!(app.account_controls.pending_switch.is_none());
            assert!(app.pending_account_switch_target.is_none());
        });
    }
}
