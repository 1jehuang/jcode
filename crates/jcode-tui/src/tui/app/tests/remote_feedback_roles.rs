use super::*;
use crate::protocol::Request;
use tokio::io::{AsyncBufReadExt, BufReader};

const ROLES: [(&str, &str); 4] = [
    ("/review", "review"),
    ("/autoreview now", "autoreview"),
    ("/judge", "judge"),
    ("/autojudge now", "autojudge"),
];

async fn split_request(
    reader: &mut BufReader<crate::transport::ReadHalf>,
) -> (u64, Option<String>, String) {
    loop {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .expect("split request timeout")
            .unwrap();
        match serde_json::from_str::<Request>(&line).unwrap() {
            Request::Split { id, feedback_role } => return (id, feedback_role, line),
            Request::ConfigureTools { .. } => {}
            other => panic!("unexpected feedback request: {other:?}"),
        }
    }
}

fn feedback_app() -> App {
    let mut app = create_test_app();
    app.is_remote = true;
    app.onboarding_startup_checked = true;
    app.session
        .set_agent_model_override("review", Some("laptop-review-choice".into()))
        .unwrap();
    app.session
        .set_agent_model_override("judge", Some("laptop-judge-choice".into()))
        .unwrap();
    app.session.save().unwrap();
    app.remote_session_id = Some(app.session.id.clone());
    app
}

#[test]
fn remote_feedback_roles_reach_immediate_and_queued_split_requests() {
    with_temp_jcode_home(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for (command, role) in ROLES {
            for queued in [false, true] {
                let mut app = feedback_app();
                app.is_processing = queued;
                app.current_message_id = queued.then_some(400);
                runtime.block_on(async {
                    let mut remote = crate::tui::backend::RemoteConnection::dummy();
                    remote.set_session_id(app.session.id.clone());
                    remote.mark_history_loaded();
                    let (reader, _writer) = remote.take_dummy_peer().unwrap().into_split();
                    let mut reader = BufReader::new(reader);
                    app.input = command.into();
                    app.cursor_pos = app.input.len();
                    app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                        .await
                        .unwrap();
                    assert_eq!(app.pending_split_request, queued);
                    if queued {
                        app.is_processing = false;
                        app.current_message_id = None;
                        super::super::remote::process_remote_followups(&mut app, &mut remote).await;
                    }
                    let (_, actual, _) = split_request(&mut reader).await;
                    assert_eq!(actual.as_deref(), Some(role), "{command} queued={queued}");
                    assert!(
                        app.pending_split_model_override.is_none(),
                        "{command} queued={queued}"
                    );
                    assert!(app.pending_split_provider_key_override.is_none());
                });
            }
        }
    });
}

#[test]
fn remote_feedback_roles_keep_server_model_and_route_after_split_response() {
    with_temp_jcode_home(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for (command, role) in ROLES {
            let mut app = feedback_app();
            runtime.block_on(async {
                let mut remote = crate::tui::backend::RemoteConnection::dummy();
                remote.set_session_id(app.session.id.clone());
                remote.mark_history_loaded();
                let (reader, _writer) = remote.take_dummy_peer().unwrap().into_split();
                let mut reader = BufReader::new(reader);
                app.input = command.into();
                app.cursor_pos = app.input.len();
                app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                    .await
                    .unwrap();
                let (id, _, _) = split_request(&mut reader).await;
                let mut child = crate::session::Session::create(Some(app.session.id.clone()), None);
                child.model = Some("server-future-feedback-model".into());
                child.provider_key = Some("server-provider-account".into());
                child.route_api_method = Some("server-api-route".into());
                child.save().unwrap();
                app.handle_server_event(
                    crate::protocol::ServerEvent::SplitResponse {
                        id,
                        new_session_id: child.id.clone(),
                        new_session_name: "feedback child".into(),
                    },
                    &mut remote,
                );
                let saved = crate::session::Session::load(&child.id).unwrap();
                assert_eq!(saved.model, child.model, "{role}");
                assert_eq!(saved.provider_key, child.provider_key, "{role}");
                assert_eq!(saved.route_api_method, child.route_api_method, "{role}");
                assert_eq!(saved.title.as_deref(), Some(role));
                assert_eq!(saved.parent_id.as_deref(), Some(app.session.id.as_str()));
                assert!(!app.pending_split_request);
                assert!(app.pending_split_startup_message.is_none());
                let startup = App::restore_input_for_reload(&child.id).unwrap();
                assert_eq!(startup.hidden_queued_system_messages.len(), 1);
                assert!(startup.hidden_queued_system_messages[0].contains(app.session.id.as_str()));
            });
        }
    });
}

#[test]
fn remote_feedback_roles_leave_ordinary_and_prompt_splits_on_legacy_wire() {
    with_temp_jcode_home(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for (label, startup) in [
            (None, None),
            (Some("Prompt"), None),
            (Some("Workspace"), Some("Unrelated startup")),
        ] {
            let mut app = feedback_app();
            runtime.block_on(async {
                let mut remote = crate::tui::backend::RemoteConnection::dummy();
                remote.set_session_id(app.session.id.clone());
                remote.mark_history_loaded();
                let (reader, _writer) = remote.take_dummy_peer().unwrap().into_split();
                let mut reader = BufReader::new(reader);
                if let Some(label) = label {
                    app.pending_split_label = Some(label.into());
                    app.pending_split_startup_message = startup.map(str::to_string);
                    app.pending_split_request = true;
                    super::super::remote::process_remote_followups(&mut app, &mut remote).await;
                } else {
                    remote.split(None).await.unwrap();
                }
                let (_, role, raw) = split_request(&mut reader).await;
                assert!(role.is_none(), "{raw}");
                assert!(!raw.contains("feedback_role"), "{raw}");
            });
        }
    });
}

#[test]
fn remote_feedback_roles_workspace_replaces_queued_feedback_without_a_role() {
    with_temp_jcode_home(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut app = feedback_app();
        app.is_processing = true;
        app.current_message_id = Some(400);
        runtime.block_on(async {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            remote.set_session_id(app.session.id.clone());
            remote.mark_history_loaded();
            let (reader, _writer) = remote.take_dummy_peer().unwrap().into_split();
            let mut reader = BufReader::new(reader);
            for command in ["/review", "/workspace add"] {
                app.input = command.into();
                app.cursor_pos = app.input.len();
                app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                    .await
                    .unwrap();
            }
            app.is_processing = false;
            app.current_message_id = None;
            super::super::remote::process_remote_followups(&mut app, &mut remote).await;
            let (_, role, raw) = split_request(&mut reader).await;
            assert!(role.is_none(), "workspace inherited feedback role: {raw}");
            assert!(app.pending_split_startup_message.is_none());
            assert!(app.pending_split_parent_session_id.is_none());
            assert!(app.pending_split_model_override.is_none());
            assert!(app.pending_split_provider_key_override.is_none());
        });
    });
}

#[test]
fn test_agents_local_feedback_choices_do_not_override_remote_server() {
    with_temp_jcode_home(|| {
        let _restore = EnvRestoreGuard::capture(["JCODE_GLOBAL_HOME"]);
        crate::env::set_var(
            "JCODE_GLOBAL_HOME",
            jcode_env::var_os("JCODE_HOME").unwrap(),
        );
        let auth_path = crate::storage::jcode_dir()
            .unwrap()
            .join("openai-auth.json");
        std::fs::write(
            auth_path,
            serde_json::json!({
                "openai_accounts": [{
                    "label": "review-test", "access_token": "at_test",
                    "refresh_token": "rt_test", "account_id": "acct_test"
                }],
                "active_openai_account": "review-test"
            })
            .to_string(),
        )
        .unwrap();
        assert!(super::super::commands::preferred_one_shot_review_override().is_some());
        let mut config = crate::config::Config::load();
        config.autoreview.model = Some("claude-api:global-review".into());
        config.autojudge.model = Some("claude-api:global-judge".into());
        config.save().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for (command, role, global) in [
            ("/review", "review", "claude-api:global-review"),
            ("/judge", "judge", "claude-api:global-judge"),
            ("/autoreview now", "review", "claude-api:global-review"),
            ("/autojudge now", "judge", "claude-api:global-judge"),
        ] {
            for (override_model, expected) in [
                (
                    Some("openai-api:session-worker"),
                    Some("openai-api:session-worker"),
                ),
                (Some("inherit"), None),
                (None, Some(global)),
            ] {
                let mut app = create_test_app();
                app.session
                    .set_agent_model_override(role, override_model.map(str::to_string))
                    .unwrap();
                let local_choice = match command {
                    "/review" => super::super::commands::current_review_model_override(&app).0,
                    "/judge" => super::super::commands::current_judge_model_override(&app).0,
                    "/autoreview now" => {
                        super::super::commands::current_autoreview_model_override(&app)
                    }
                    "/autojudge now" => {
                        super::super::commands::current_autojudge_model_override(&app)
                    }
                    _ => unreachable!(),
                };
                assert_eq!(
                    local_choice.as_deref(),
                    expected,
                    "{command} with {override_model:?}"
                );
                app.is_remote = true;
                app.is_processing = true;
                app.input = command.to_string();
                app.cursor_pos = app.input.len();
                let mut remote = crate::tui::backend::RemoteConnection::dummy();
                rt.block_on(app.handle_remote_key(
                    KeyCode::Enter,
                    KeyModifiers::empty(),
                    &mut remote,
                ))
                .unwrap();
                assert_eq!(
                    app.pending_split_model_override.as_deref(),
                    None,
                    "{command} with {override_model:?}"
                );
                assert!(
                    app.pending_split_provider_key_override.is_none(),
                    "configured routing must not acquire the legacy preferred reviewer pin"
                );
            }
        }
        config.autoreview.model = Some("inherit".into());
        config.autojudge.model = Some("inherit".into());
        config.save().unwrap();
        for (command, role) in [("/review", "review"), ("/judge", "judge")] {
            let mut app = create_test_app();
            app.session.set_agent_model_override(role, None).unwrap();
            app.is_remote = true;
            app.is_processing = true;
            app.input = command.to_string();
            app.cursor_pos = app.input.len();
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
                .unwrap();
            assert!(
                app.pending_split_model_override.is_none(),
                "{command} must honor global inherit"
            );
            assert!(app.pending_split_provider_key_override.is_none());
        }
    });
}
