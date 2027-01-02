use super::*;

const ASTRA: &str = "gpt-6.3-astra";
const EXHAUSTED: &str = "selected serverless account has exhausted its usage quota";

fn submitted_serverless_turn(
    rt: &tokio::runtime::Runtime,
    target_provider: &str,
) -> (App, crate::tui::backend::RemoteConnection) {
    write_test_config("[provider]\ncross_provider_failover = \"countdown\"\n");
    seed_failover_openai_accounts();
    for label in ["openai-1", "openai-2"] {
        crate::provider::populate_account_models_for_scope(label, vec![ASTRA.into()]);
    }
    crate::auth::account_pool::AccountPool {
        excluded: vec!["openai:openai-1".into()],
        ..Default::default()
    }
    .save()
    .unwrap();

    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("serverless".into());
    app.remote_provider_model = Some(ASTRA.into());
    app.remote_provider_oauth_account_label = Some("openai-source".into());
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
    app.session.route_api_method = Some("openai-oauth".into());
    let mut excluded = openai_oauth_route(ASTRA);
    excluded.api_method = "openai-oauth@openai-1".into();
    let mut target = openai_oauth_route(ASTRA);
    target.api_method = "openai-oauth@openai-2".into();
    target.provider = target_provider.into();
    app.remote_model_options = vec![openai_oauth_route(ASTRA), excluded, target];
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    connection.mark_history_loaded();
    rt.block_on(remote::submit_prepared_remote_input(
        &mut app,
        &mut connection,
        input::PreparedInput {
            raw_input: "check @file".into(),
            expanded: "check expanded file".into(),
            images: vec![],
            file_chips: Vec::new(),
        },
    ))
    .unwrap();
    // Failover must still know the requested source without promoting it
    // to billing or cache identity before the gateway serves this request.
    assert!(app.startup_oauth_account_label().is_none());
    assert!(app.remote_resolved_credential.is_none());
    assert!(app.confirmed_serverless_account_key().is_none());
    (app, connection)
}

fn serverless_quota_error(id: u64, retry_after_secs: Option<u64>) -> crate::protocol::ServerEvent {
    crate::protocol::ServerEvent::Error {
        id,
        message: format!(
            "turn failed (429 Too Many Requests): turn execution or persistence failed: {EXHAUSTED}"
        ),
        retry_after_secs,
    }
}

fn pinned_quota_error(id: u64) -> crate::protocol::ServerEvent {
    let mut event = serverless_quota_error(id, Some(60));
    if let crate::protocol::ServerEvent::Error { message, .. } = &mut event {
        *message = crate::provider::ProviderFailoverPrompt {
            from_provider: "serverless".into(),
            from_label: "openai-oauth@openai-source".into(),
            to_provider: "serverless".into(),
            to_label: "another login".into(),
            target_route: None,
            reason: message.clone(),
            estimated_input_chars: 19,
            estimated_input_tokens: 5,
        }
        .to_error_message();
    }
    event
}

#[test]
fn pinned_quota_auto_account_reaches_daemon_without_resending() {
    use crossterm::event::{KeyCode, KeyModifiers};
    use tokio::io::{AsyncBufReadExt, BufReader};

    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let (mut app, mut connection) = submitted_serverless_turn(&rt, "OpenAI");
        let mut peer = BufReader::new(connection.take_dummy_peer().unwrap());
        let id = app.current_message_id.unwrap();
        app.handle_server_event(pinned_quota_error(id), &mut connection);
        assert!(app.pending_fallback_offer.is_some());
        let next = connection.next_request_id_for_test();
        app.input = "/model  auto-accoun".into();
        app.cursor_pos = app.input.len();
        app.sync_model_picker_preview_from_input();
        assert!(
            app.inline_interactive_state
                .as_ref()
                .is_some_and(|p| p.preview)
        );
        rt.block_on(async {
            app.handle_remote_key(KeyCode::Char('t'), KeyModifiers::NONE, &mut connection)
                .await
                .unwrap();
            assert!(app.inline_interactive_state.is_none());
            app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut connection)
                .await
                .unwrap();
            remote::process_remote_followups(&mut app, &mut connection).await;
            assert_eq!(connection.next_request_id_for_test(), next + 1);
            let mut line = String::new();
            loop {
                line.clear();
                assert!(
                    tokio::time::timeout(
                        std::time::Duration::from_secs(1),
                        peer.read_line(&mut line)
                    )
                    .await
                    .unwrap()
                    .unwrap()
                        > 0
                );
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                if request["id"] == next {
                    assert_eq!(request["type"], "set_model");
                    assert_eq!(request["model"], "auto-account");
                    break;
                }
            }
        });
        assert!(!app.apply_pending_fallback_offer());
        assert!(app.pending_fallback_resend.is_none());
        assert!(app.current_message_id.is_none());
        assert_eq!(
            App::model_picker_preview_filter("/model auto-account-v2").as_deref(),
            Some("auto-account-v2")
        );
    });
}

#[test]
fn pinned_quota_offers_only_an_approved_login_and_requires_explicit_acceptance() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for backup in [true, false] {
        with_temp_jcode_home(|| {
            let (mut app, mut connection) = submitted_serverless_turn(&rt, "OpenAI");
            // Another inference can have expired all serving account metadata.
            app.hosted_failover_source = None;
            app.session.route_api_method = None;
            app.auto_poke_incomplete_todos = true;
            let mut source = openai_oauth_route(ASTRA);
            source.api_method = "openai-oauth@openai-source".into();
            app.remote_model_options.insert(0, source);
            if !backup {
                app.remote_model_options.last_mut().unwrap().model = "gpt-5.5".into();
                app.remote_model_options
                    .push(claude_oauth_route("claude-sonnet-4"));
                let mut metered = openai_oauth_route(ASTRA);
                metered.api_method = "openai-api".into();
                app.remote_model_options.push(metered);
            }
            let before = connection.next_request_id_for_test();
            let id = app.current_message_id.unwrap();
            app.handle_server_event(pinned_quota_error(id), &mut connection);
            rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
            assert_eq!(connection.next_request_id_for_test(), before);
            assert!(app.pending_provider_failover.is_none());
            assert!(app.pending_automatic_failover_route.is_none());
            assert!(app.pending_fallback_resend.is_none());
            assert!(app.rate_limit_pending_message.is_none() && app.rate_limit_reset.is_none());
            assert!(!app.auto_poke_incomplete_todos);
            assert_eq!(app.input, "check @file");
            assert!(app.confirmed_serverless_account_key().is_none());
            assert!(
                app.display_messages()
                    .iter()
                    .any(|m| m.content.contains("/model auto-account"))
            );
            assert!(
                !app.display_messages()
                    .iter()
                    .any(|m| m.content.contains("turn failed")
                        || m.content.contains("[jcode-provider-failover]"))
            );
            assert_eq!(app.apply_pending_fallback_offer(), backup);
            if !backup {
                return;
            }
            assert!(!app.apply_pending_fallback_offer());
            let selection = app.pending_route_selection.take().unwrap();
            assert_eq!(selection.api_method, "openai-oauth@openai-2");
            assert_eq!(selection.model, ASTRA);
            app.pending_automatic_failover_route = Some(selection);
            app.pending_automatic_failover_request_id = Some(42);
            app.remote_model_switch_in_flight = true;
            rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
            assert_eq!(connection.next_request_id_for_test(), before);
            app.handle_server_event(
                crate::protocol::ServerEvent::ModelChanged {
                    id: 42,
                    model: ASTRA.into(),
                    provider_name: Some("serverless".into()),
                    provider_oauth_account_label: Some("openai-2".into()),
                    resolved_credential: Some(jcode_provider_core::ResolvedCredential::Oauth),
                    provider_oauth_email: None,
                    reasoning_effort: None,
                    context_window: None,
                    error: None,
                },
                &mut connection,
            );
            for _ in 0..2 {
                rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
            }
            assert_eq!(connection.next_request_id_for_test(), before + 1);
            assert_eq!(
                app.rate_limit_pending_message.as_ref().unwrap().content,
                "check expanded file"
            );
            assert_eq!(
                app.display_messages()
                    .iter()
                    .filter(|m| m.role == "user")
                    .count(),
                1
            );
            assert!(app.input.is_empty());
        });
    }
}

#[test]
fn serverless_quota_failover_resends_once_only_on_exact_relay_confirmation() {
    use crate::protocol::ServerEvent;
    use jcode_provider_core::ResolvedCredential::{ApiKey, Oauth};

    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let named = "OpenAI (openai-2)";
    for (catalog_label, provider, model, account, auth, should_retry) in [
        ("OpenAI", "serverless", ASTRA, "openai-2", Oauth, true),
        (named, "serverless", ASTRA, "openai-2", Oauth, true),
        (named, "Anthropic", ASTRA, "openai-2", Oauth, false),
        (named, "serverless", ASTRA, "openai-1", Oauth, false),
        (named, "serverless", ASTRA, "openai-2", ApiKey, false),
        (named, "serverless", "gpt-5.4", "openai-2", Oauth, false),
    ] {
        with_temp_jcode_home(|| {
            let (mut app, mut connection) = submitted_serverless_turn(&rt, catalog_label);
            app.input = "next draft".into();
            app.cursor_pos = 3;
            let start = app.display_messages().len();
            app.handle_server_event(
                serverless_quota_error(
                    app.current_message_id.unwrap(),
                    (catalog_label == "OpenAI").then_some(60),
                ),
                &mut connection,
            );
            assert!(app.rate_limit_reset.is_none());
            assert!(app.pending_fallback_offer.is_none());
            assert_eq!(
                app.pending_automatic_failover_route
                    .as_ref()
                    .unwrap()
                    .routed_model_spec(),
                format!("openai-oauth@openai-2:{ASTRA}")
            );
            rt.block_on(remote::handle_tick(&mut app, &mut connection));
            let request = app.pending_automatic_failover_request_id.unwrap();
            let before = connection.next_request_id_for_test();
            let ack = |id| ServerEvent::ModelChanged {
                id,
                model: model.into(),
                provider_name: Some(provider.into()),
                provider_oauth_account_label: Some(account.into()),
                resolved_credential: Some(auth),
                provider_oauth_email: None,
                reasoning_effort: None,
                context_window: None,
                error: None,
            };
            // An unsolicited identity update cannot release a held resend.
            app.handle_server_event(ack(0), &mut connection);
            rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
            assert_eq!(app.pending_automatic_failover_request_id, Some(request));
            assert_eq!(connection.next_request_id_for_test(), before);
            let pending = &app.display_messages()[start..];
            assert!(pending.iter().any(|m| m.content.contains("out of quota")));
            assert!(
                pending
                    .iter()
                    .any(|m| m.content.starts_with("↪ Switching to "))
            );
            let interleaved = should_retry && catalog_label == named;
            if interleaved {
                app.push_display_message(DisplayMessage::error("Unrelated tool error"));
            }
            app.handle_server_event(ack(request), &mut connection);
            if interleaved {
                app.push_display_message(DisplayMessage::system("Catalog refreshed"));
            }
            for _ in 0..2 {
                rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
            }
            assert_eq!(
                connection.next_request_id_for_test(),
                before + u64::from(should_retry),
                "{catalog_label}: {provider} {model} {account} {auth:?}"
            );
            assert!(app.pending_fallback_resend.is_none());
            assert_eq!(app.input, "next draft");
            assert_eq!(app.cursor_pos, 3);
            assert_eq!(
                app.display_messages()
                    .iter()
                    .filter(|m| m.role == "user")
                    .count(),
                1
            );
            let notices: Vec<_> = app.display_messages()[start..]
                .iter()
                .map(|m| (m.role.as_str(), m.content.as_str()))
                .collect();
            if should_retry {
                let confirmed = (
                    "system",
                    "✓ Usage limit reached. Switched to account openai-2. Retrying.",
                );
                if interleaved {
                    assert_eq!(
                        notices,
                        [
                            ("error", "Unrelated tool error"),
                            confirmed,
                            ("system", "Catalog refreshed"),
                        ]
                    );
                } else {
                    assert_eq!(notices, [confirmed]);
                }
                let retry = app.rate_limit_pending_message.as_ref().unwrap();
                assert_eq!(retry.content, "check expanded file");
                assert_eq!(retry.retry_attempts, 1);
                assert_eq!(
                    app.session.route_api_method.as_deref(),
                    Some("openai-oauth@openai-2")
                );
            } else {
                assert!(
                    notices
                        .iter()
                        .any(|(_, text)| text.contains("out of quota"))
                );
                assert!(
                    !notices.iter().any(|(_, text)| text.contains("Switching")
                        || text.contains("Switched")
                        || text.contains("Retrying")),
                    "{notices:?}"
                );
                assert!(app.rate_limit_pending_message.is_none());
                assert_eq!(
                    app.session.route_api_method.as_deref(),
                    Some("openai-oauth")
                );
                assert!(
                    app.display_messages()
                        .iter()
                        .any(|m| m.content.contains("check @file") && m.role == "system")
                );
            }
        });
    }
}

#[test]
fn serverless_quota_never_cycles_back_to_the_first_login() {
    use crate::protocol::ServerEvent;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for third in [false, true] {
        with_temp_jcode_home(|| {
            let (mut app, mut connection) = submitted_serverless_turn(&rt, "OpenAI");
            let source = crate::auth::codex::upsert_account_from_tokens(
                "openai-source",
                "fake-source",
                "fixture-source-refresh",
                None,
                None,
            )
            .unwrap();
            app.remote_provider_oauth_account_label = Some(source.clone());
            crate::provider::populate_account_models_for_scope(
                &source,
                vec![ASTRA.into(), "gpt-5.4".into()],
            );
            let labels = [source.as_str(), "openai-2", "openai-1"];
            let labels = &labels[..if third { 3 } else { 2 }];
            crate::auth::account_pool::AccountPool {
                members: labels
                    .iter()
                    .map(|label| format!("openai:{label}"))
                    .collect(),
                ..Default::default()
            }
            .save()
            .unwrap();
            let mut routes: Vec<_> = labels
                .iter()
                .map(|label| {
                    let mut route = openai_oauth_route(ASTRA);
                    route.api_method = format!("openai-oauth@{label}");
                    route
                })
                .collect();
            let mut sibling_model = routes[0].clone();
            sibling_model.model = "gpt-5.4".into();
            routes.push(sibling_model);
            // A fast first failure can arrive before GetModelCatalog completes.
            app.remote_model_options.clear();
            app.handle_server_event(
                ServerEvent::AvailableModelsUpdated {
                    provider_name: Some("serverless".into()),
                    provider_model: Some(ASTRA.into()),
                    available_models: vec![ASTRA.into(), "gpt-5.4".into()],
                    available_model_routes: routes,
                },
                &mut connection,
            );
            app.handle_server_event(
                serverless_quota_error(app.current_message_id.unwrap(), None),
                &mut connection,
            );
            rt.block_on(remote::handle_tick(&mut app, &mut connection));
            assert_eq!(
                app.automatic_failover_targets[0].exhausted_account,
                Some(format!("openai:{source}"))
            );
            let id = app.pending_automatic_failover_request_id.unwrap();
            app.handle_server_event(
                ServerEvent::ModelChanged {
                    id,
                    model: ASTRA.into(),
                    provider_name: Some("serverless".into()),
                    provider_oauth_account_label: Some("openai-2".into()),
                    resolved_credential: Some(jcode_provider_core::ResolvedCredential::Oauth),
                    provider_oauth_email: None,
                    reasoning_effort: None,
                    context_window: None,
                    error: None,
                },
                &mut connection,
            );
            rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
            app.handle_server_event(
                serverless_quota_error(app.current_message_id.unwrap(), None),
                &mut connection,
            );
            assert!(app.pending_automatic_failover_route.is_none());
            assert!(app.pending_fallback_offer.is_none());
            if third {
                let next = app.pending_provider_failover.as_ref().unwrap();
                assert_eq!(
                    next.prompt.target_route.as_deref(),
                    Some("openai-oauth@openai-1:gpt-6.3-astra")
                );
            } else {
                assert!(app.pending_provider_failover.is_none());
                assert!(app.rate_limit_pending_message.is_none());
                assert_eq!(app.input, "check @file");
            }
        });
    }
}

#[test]
fn serverless_quota_route_error_keeps_the_cause_but_not_the_switch_promise() {
    use crate::protocol::ServerEvent;

    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let (mut app, mut connection) = submitted_serverless_turn(&rt, "OpenAI (openai-2)");
        app.handle_server_event(
            serverless_quota_error(app.current_message_id.unwrap(), None),
            &mut connection,
        );
        rt.block_on(remote::handle_tick(&mut app, &mut connection));
        app.handle_server_event(
            ServerEvent::Error {
                id: app.pending_automatic_failover_request_id.unwrap(),
                message: "Route denied".into(),
                retry_after_secs: None,
            },
            &mut connection,
        );
        rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
        assert_eq!(app.input, "check @file");
        let messages = app.display_messages();
        assert!(messages.iter().any(|m| m.content.contains("out of quota")));
        assert!(messages.iter().any(|m| m.content.contains("Route denied")));
        assert!(!messages.iter().any(|m| m.content.contains("Switching")));
    });
}

#[test]
fn serverless_quota_manual_offer_keeps_its_normal_resend_notice() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let (mut app, mut connection) = submitted_serverless_turn(&rt, "OpenAI (openai-2)");
        write_test_config("[provider]\ncross_provider_failover = \"manual\"\n");
        app.handle_server_event(
            serverless_quota_error(app.current_message_id.unwrap(), None),
            &mut connection,
        );
        assert!(app.apply_pending_fallback_offer());
        // The manual SetRoute dispatcher uses the same confirmation fence.
        let selection = app.pending_route_selection.take().unwrap();
        let account = selection.account_label().unwrap().to_owned();
        app.pending_automatic_failover_route = Some(selection);
        app.pending_automatic_failover_request_id = Some(42);
        app.remote_model_switch_in_flight = true;
        app.handle_server_event(
            crate::protocol::ServerEvent::ModelChanged {
                id: 42,
                model: ASTRA.into(),
                provider_name: Some("serverless".into()),
                provider_oauth_account_label: Some(account),
                resolved_credential: Some(jcode_provider_core::ResolvedCredential::Oauth),
                provider_oauth_email: None,
                reasoning_effort: None,
                context_window: None,
                error: None,
            },
            &mut connection,
        );
        rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
        let messages = app.display_messages();
        assert!(messages.iter().any(|m| {
            m.content
                .contains("Retrying your message after switching routes")
        }));
        assert!(
            !messages
                .iter()
                .any(|m| m.content.contains("Switched to account"))
        );
    });
}

#[test]
fn serverless_quota_after_tool_never_switches_or_replays() {
    use crate::protocol::ServerEvent;

    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let (mut app, mut connection) = submitted_serverless_turn(&rt, "OpenAI (openai-2)");
        let before = connection.next_request_id_for_test();
        app.handle_server_event(
            ServerEvent::ToolDone {
                id: "tool-1".into(),
                name: "edit".into(),
                output: "done".into(),
                error: None,
            },
            &mut connection,
        );
        app.handle_server_event(
            ServerEvent::Error {
                id: app.current_message_id.unwrap(),
                message: format!("turn failed (409 Conflict): turn execution or persistence failed: {} {EXHAUSTED}", crate::network_retry::HOSTED_NO_REPLAY),
                retry_after_secs: Some(1),
            },
            &mut connection,
        );
        rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
        assert_eq!(connection.next_request_id_for_test(), before);
        assert!(app.pending_provider_failover.is_none());
        assert!(app.pending_automatic_failover_route.is_none());
        assert!(app.pending_fallback_resend.is_none());
        assert!(app.pending_fallback_offer.is_none());
        assert!(app.rate_limit_pending_message.is_none());
        assert!(app.rate_limit_reset.is_none());
        assert_eq!(app.input, "check @file");
        assert_eq!(
            app.display_messages()
                .iter()
                .filter(|m| m.content.contains("Check completed tools"))
                .count(),
            1
        );
        assert!(!app.display_messages().iter().any(
            |m| m.content.contains("turn failed") || m.content.contains("/model auto-account")
        ));
    });
}

#[test]
fn test_remote_fallback_offer_accept_stages_switch_and_resends() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    app.is_remote = true;
    app.remote_provider_name = Some("OpenAI".to_string());
    app.remote_provider_model = Some("gpt-5.5".to_string());
    app.remote_model_options = vec![
        openai_oauth_route("gpt-5.5"),
        claude_oauth_route("claude-sonnet-4"),
    ];
    app.rate_limit_pending_message = Some(PendingRemoteMessage {
        jarvis_voice: false,
        content: "hi".to_string(),
        images: vec![],
        is_system: false,
        system_reminder: None,
        auto_retry: false,
        retry_attempts: 0,
        retry_at: None,
    });
    app.last_submitted_input = Some("hi".to_string());
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;

    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 22,
            message: "OpenAI token refresh failed; run /login to re-authenticate: refresh_token_invalidated".to_string(),
            retry_after_secs: None,
        },
        &mut remote,
    );
    assert!(app.pending_fallback_offer.is_some());

    assert!(app.apply_pending_fallback_offer());
    assert!(
        app.pending_route_selection.is_some(),
        "accept should stage a SetRoute request for the remote dispatcher"
    );
    let staged = app
        .pending_fallback_resend
        .as_ref()
        .expect("accept should stage the failed payload for resend");
    assert_eq!(staged.content, "hi");

    // Server confirms the switch.
    app.pending_route_selection = None;
    app.remote_model_switch_in_flight = true;
    app.handle_server_event(
        crate::protocol::ServerEvent::ModelChanged {
            context_window: None,
            id: 0,
            model: "claude-sonnet-4".to_string(),
            provider_name: Some("Anthropic".to_string()),
            error: None,
            provider_oauth_email: None,
            provider_oauth_account_label: None,
            resolved_credential: None,
            reasoning_effort: None,
        },
        &mut remote,
    );
    assert!(!app.remote_model_switch_in_flight);

    // The followup dispatcher resends the failed payload on the new route.
    rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
    assert!(app.pending_fallback_resend.is_none());
    assert!(app.is_processing, "resend should start a new turn");
    assert_eq!(
        app.display_messages()
            .iter()
            .filter(|m| m
                .content
                .contains("Retrying your message after switching routes"))
            .count(),
        1
    );
    assert!(matches!(app.status, ProcessingStatus::Sending));
    let pending = app
        .rate_limit_pending_message
        .as_ref()
        .expect("resend should repopulate the pending retry slot");
    assert_eq!(pending.content, "hi");
}

/// A failed route switch must drop the staged resend instead of firing it on
/// the old (broken) route.
#[test]
fn test_remote_fallback_resend_dropped_when_switch_fails() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    app.is_remote = true;
    app.pending_fallback_resend = Some(crate::tui::app::FallbackResendPayload {
        retry_attempts: 0,
        content: "hi".to_string(),
        images: vec![],
        is_system: false,
        auto_retry: false,
        system_reminder: None,
        raw_input: Some("hi".to_string()),
        file_chips: vec![],
    });
    app.remote_model_switch_in_flight = true;

    app.handle_server_event(
        crate::protocol::ServerEvent::ModelChanged {
            context_window: None,
            id: 0,
            model: "claude-sonnet-4".to_string(),
            provider_name: None,
            error: Some("switch failed".to_string()),
            provider_oauth_email: None,
            provider_oauth_account_label: None,
            resolved_credential: None,
            reasoning_effort: None,
        },
        &mut remote,
    );

    assert!(app.pending_fallback_resend.is_none());
    assert_eq!(
        app.input, "hi",
        "prompt should be restored to the input box"
    );

    rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
    assert!(!app.is_processing, "no resend should fire");
}

#[test]
fn test_antigravity_individual_quota_429_immediately_auto_fails_over_without_rate_limit_hold() {
    let antigravity_429 = r#"Antigravity generateContent failed (HTTP 429 Too Many Requests): {
  "error": {
    "code": 429,
    "message": "Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 2h16m14s.",
    "status": "RESOURCE_EXHAUSTED",
    "details": [
      {
        "@type": "type.googleapis.com/google.rpc.ErrorInfo",
        "reason": "QUOTA_EXHAUSTED",
        "metadata": {
          "model": "gemini-4-neon-low",
          "quotaResetDelay": "2h16m14.39368445s"
        }
      },
      {
        "@type": "type.googleapis.com/google.rpc.RetryInfo",
        "retryDelay": "8174.393684450s"
      }
    ]
  }
}"#;

    for initial_route_api_method in [Some("https".to_string()), None] {
        with_temp_jcode_home(|| {
            write_test_config(
                "[provider]\ncross_provider_failover = \"countdown\"\nexhausted_usage_immediate_failover = true\n",
            );
            seed_failover_openai_accounts();
            crate::auth::account_pool::AccountPool {
                members: vec!["antigravity".into(), "openai:openai-2".into()],
                excluded: vec![],
                ..Default::default()
            }
            .save()
            .unwrap();

            let rt = tokio::runtime::Runtime::new().unwrap();
            let _guard = rt.enter();
            let mut app = create_test_app();
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            remote.mark_history_loaded();
            app.is_remote = true;
            app.remote_provider_name = Some("Antigravity".into());
            app.remote_provider_model = Some("gemini-4-neon-low".into());
            app.session.route_api_method = initial_route_api_method.clone();
            app.remote_model_options = vec![
                crate::provider::ModelRoute {
                    model: "gemini-4-neon-high".into(),
                    provider: "Antigravity".into(),
                    api_method: "https".into(),
                    available: true,
                    detail: String::new(),
                    usage: None,
                    cheapness: None,
                },
                crate::provider::ModelRoute {
                    model: "gpt-5.4".into(),
                    provider: "OpenAI".into(),
                    api_method: "openai-oauth@openai-2".into(),
                    available: true,
                    detail: String::new(),
                    usage: None,
                    cheapness: None,
                },
            ];
            app.is_processing = true;
            app.status = ProcessingStatus::Streaming;
            app.current_message_id = Some(42);
            app.rate_limit_pending_message = Some(PendingRemoteMessage {
                jarvis_voice: false,
                content: "keep going".into(),
                images: vec![],
                is_system: false,
                system_reminder: None,
                auto_retry: false,
                retry_attempts: 0,
                retry_at: None,
            });

            app.handle_server_event(
                crate::protocol::ServerEvent::Error {
                    id: 42,
                    message: antigravity_429.to_string(),
                    retry_after_secs: None,
                },
                &mut remote,
            );

            assert!(
                app.rate_limit_reset.is_none(),
                "exhausted Antigravity quota must not park on rate_limit_reset (route_api_method={initial_route_api_method:?})"
            );
            assert!(
                app.pending_fallback_offer.is_none(),
                "pooled Antigravity failover must be automatic, not a manual Ctrl+Y offer (route_api_method={initial_route_api_method:?})"
            );
            assert_eq!(
                app.pending_automatic_failover_route
                    .as_ref()
                    .map(|route| (route.api_method.as_str(), route.model.as_str())),
                Some(("openai-oauth@openai-2", "gpt-5.4")),
                "must immediately stage failover to next pooled account (route_api_method={initial_route_api_method:?})"
            );
            assert_eq!(
                app.pending_fallback_resend
                    .as_ref()
                    .map(|payload| payload.content.as_str()),
                Some("keep going"),
                "must retain failed turn payload for automatic resend"
            );
        });
    }
}

/// A failed turn restores the saved file chips with the prompt so a retry
/// re-attaches the same files instead of sending plain paths.
#[test]
fn restore_failed_input_to_box_restores_file_chips() {
    let mut app = create_test_app();
    app.last_submitted_input = Some("review src/main.rs".to_string());
    app.last_submitted_file_chips = Some(vec![std::path::PathBuf::from("src/main.rs")]);

    app.restore_failed_input_to_box();

    assert_eq!(app.input, "review src/main.rs");
    assert_eq!(
        app.file_chips,
        vec![std::path::PathBuf::from("src/main.rs")],
        "retry must re-attach the submitted chips"
    );
}
