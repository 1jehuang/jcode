// First-frame session facts seeded from the last launch (`remote_header_hint`).

#[test]
fn serverless_startup_limits_render_until_the_first_live_report() {
    use crate::tui::{info_widget_overview::render_overview_usage, ui::header};
    with_temp_jcode_home(|| {
        let _render = crate::tui::ui::render_state_test_lock();
        let _env = EnvRestoreGuard::capture(["JCODE_SSH_REMOTE", "JCODE_SOCKET"]);
        crate::env::remove_var("JCODE_SSH_REMOTE");
        crate::env::remove_var("JCODE_SOCKET");
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                header::set_test_logins(&[]);
                crate::usage::clear_remote_account_usage();
            }
        }
        let _reset = Reset;
        let mut app = provisional_facts_app("gpt-6.1-sol");
        app.remote_provider_name = Some("OpenAI".into());
        app.remote_provider_oauth_account_label = Some("work".into());
        app.remote_session_facts_provisional = false;
        app.clear_remote_startup_phase();
        let report = |ratio| {
            let mut row = remote_account_fixture("work");
            row.email = Some("alice@example.test".into());
            row.primary_label = Some("5-hour".into());
            row.five_hour_ratio = Some(ratio);
            row
        };
        let weekly_report = |ratio, days, hours| {
            let reset = chrono::Utc::now()
                + chrono::TimeDelta::days(days)
                + chrono::TimeDelta::hours(hours)
                + chrono::TimeDelta::minutes(30);
            let mut row = report(ratio);
            row.secondary_label = Some("7-day".into());
            row.seven_day_ratio = Some(1.0);
            row.seven_day_resets_at = Some(reset.to_rfc3339());
            row
        };
        let receive = |app: &mut App, openai| {
            // Dropping the runtime also joins the background cache writer.
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _guard = runtime.enter();
            let event = crate::protocol::ServerEvent::AccountUsage {
                id: 1,
                anthropic: vec![],
                openai,
            };
            assert!(
                app.handle_server_event(event, &mut crate::tui::backend::RemoteConnection::dummy())
            );
        };
        let overview = |app: &App| {
            let mut data = app.info_widget_data();
            data.usage_display_used = false;
            render_overview_usage(&data, 32)
                .into_iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let header = |app: &App| {
            let (main, extra) = header::build_header_sections(app, 100);
            main.iter()
                .chain(&extra)
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let launch = || {
            crate::usage::clear_remote_account_usage();
            header::set_test_logins(&[("openai", "work", "alice@example.test")]);
        };
        launch();
        assert!(overview(&app).contains("Loading…"));
        assert!(header(&app).contains("limits pending"));
        receive(&mut app, vec![weekly_report(0.25, 2, 14)]);

        crate::server::set_socket_path("/unrelated/custom.sock");
        launch();
        assert!(overview(&app).contains("Loading…"));
        assert!(header(&app).contains("limits pending"));

        // A fresh serverless daemon has a new socket and no daemon mirror.
        crate::server::set_socket_path(&format!(
            "/tmp/jcode-serverless-{}.sock",
            std::process::id()
        ));
        app.remote_provider_name = Some("serverless".into());
        launch();
        let pending = header(&app);
        assert!(
            pending.contains("75% left") && pending.contains("cached"),
            "{pending}"
        );
        assert!(pending.contains("0% left · resets in 2d 14h"), "{pending}");
        assert!(!pending.contains("limits pending"));
        let sidebar = overview(&app);
        assert!(
            sidebar.contains("75% left") && sidebar.contains("cached"),
            "{sidebar}"
        );
        assert!(!crate::usage::remote_account_usage_received());
        assert!(crate::usage::remote_account_list().is_none());
        app.remote_provider_oauth_account_label = Some("other".into());
        assert!(overview(&app).contains("Loading…"));
        app.remote_provider_oauth_account_label = Some("work".into());
        app.remote_provider_oauth_email = Some(crate::protocol::ProviderOAuthEmail::new(
            "mismatch@example.test",
        ));
        assert!(overview(&app).contains("Loading…"));
        app.remote_provider_oauth_email = None;
        app.usage_reset.openai_quota_rejected = true;
        assert!(overview(&app).contains("Usage limit reached"));
        app.usage_reset.openai_quota_rejected = false;

        receive(&mut app, vec![weekly_report(0.6, 4, 9)]);
        let live_header = header(&app);
        assert!(
            live_header.contains("0% left · resets in 4d 9h"),
            "{live_header}"
        );
        assert!(!live_header.contains("2d 14h"), "{live_header}");
        for text in [live_header, overview(&app)] {
            assert!(text.contains("40% left"), "{text}");
            assert!(
                !text.contains("cached") && !text.contains("75% left"),
                "{text}"
            );
        }
        let mut error = report(0.6);
        error.five_hour_ratio = None;
        error.error = Some("Usage authentication failed (401)".into());
        receive(&mut app, vec![error]);
        assert!(header(&app).contains("usage fetch needs login"));
        assert!(overview(&app).is_empty());
        receive(&mut app, vec![]);
        assert!(!header(&app).contains("75% left"));
        assert!(overview(&app).is_empty());
    });
}

#[test]
fn ssh_account_header_uses_daemon_identity() {
    with_ssh_remote_test_home(|| {
        let mut app = App::new_for_remote(None);
        app.remote_provider_name = Some("OpenAI".into());
        app.remote_provider_model = Some("gpt-6.1-sol".into());
        app.clear_remote_startup_phase();
        app.remote_provider_oauth_account_label = Some("remote-work".into());
        crate::usage::set_remote_account_usage(
            Vec::new(),
            vec![remote_account_fixture("remote-work")],
        );
        assert_eq!(
            crate::tui::TuiState::startup_oauth_account_label(&app).as_deref(),
            Some("remote-work")
        );
        let (persistent, secondary) = crate::tui::ui::header::build_header_sections(&app, 120);
        let text = persistent
            .iter()
            .chain(secondary.iter())
            .flat_map(|line| line.spans.iter())
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(
            text.contains("> "),
            "daemon account must be selected: {text}"
        );
        assert!(text.contains("Account router on test-remote"), "{text}");
        crate::usage::clear_remote_account_usage();
        // Missing daemon identity must not fall back to host-local credentials.
        app.remote_provider_oauth_account_label = None;
        app.session.route_api_method = None;
        assert!(crate::tui::TuiState::startup_oauth_account_label(&app).is_none());
    });
}

#[test]
fn same_model_account_acknowledgement_redraws_and_replaces_identity() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = provisional_facts_app("gpt-6.1-sol");
        app.remote_session_facts_provisional = false;
        app.remote_provider_oauth_account_label = Some("personal".into());
        app.remote_model_switch_in_flight = true;
        app.remote_available_service_tiers = Some(vec![]);
        app.usage_reset.openai_quota_rejected = true;
        let before = app.display_messages.len();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        for label in [Some("work"), None] {
            if let Some(label) = label {
                app.pending_account_switch_target = Some(crate::tui::AccountPickerAction::Switch {
                    provider_id: "openai".into(),
                    label: label.into(),
                });
            }
            let event = serde_json::from_value(serde_json::json!({
                "type": "model_changed",
                "id": 0,
                "model": "gpt-6.1-sol",
                "provider_name": "OpenAI",
                "provider_oauth_account_label": label,
                "resolved_credential": "oauth"
            }))
            .unwrap();
            assert!(app.handle_server_event(event, &mut remote));
            assert!(!app.remote_model_switch_in_flight);
            assert!(app.pending_account_switch_target.is_none());
            assert_eq!(
                app.session.route_api_method.as_deref(),
                Some(if label.is_some() {
                    "openai-oauth@work"
                } else {
                    "openai-oauth"
                })
            );
            assert_eq!(app.remote_provider_oauth_account_label.as_deref(), label);
            assert_eq!(
                crate::tui::TuiState::startup_oauth_account_label(&app).as_deref(),
                label
            );
            assert_eq!(
                app.status_notice().as_deref(),
                Some(if label.is_some() {
                    "Account → work"
                } else {
                    "Account updated"
                })
            );
            assert!(app.remote_available_service_tiers.is_none());
            assert!(!app.usage_reset.openai_quota_rejected);
            assert_eq!(app.display_messages.len(), before);
        }
    });
}

#[test]
fn failed_account_acknowledgement_redraws_without_replacing_identity() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = provisional_facts_app("gpt-6.1-sol");
        app.remote_provider_oauth_account_label = Some("personal".into());
        app.remote_model_switch_in_flight = true;
        app.session.route_api_method = Some("openai-oauth@personal".into());
        app.pending_account_switch_target = Some(crate::tui::AccountPickerAction::Switch {
            provider_id: "openai".into(),
            label: "work".into(),
        });
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let event = serde_json::from_value(serde_json::json!({
            "type": "model_changed",
            "id": 0,
            "model": "gpt-6.1-sol",
            "error": "Account unavailable",
            "provider_oauth_account_label": "work"
        }))
        .unwrap();
        assert!(app.handle_server_event(event, &mut remote));
        assert!(!app.remote_model_switch_in_flight);
        assert!(app.pending_account_switch_target.is_none());
        assert_eq!(
            app.session.route_api_method.as_deref(),
            Some("openai-oauth@personal")
        );
        assert_eq!(
            app.status_notice().as_deref(),
            Some("Account switch failed")
        );
        assert_eq!(
            app.remote_provider_oauth_account_label.as_deref(),
            Some("personal")
        );
    });
}

#[test]
fn queued_account_acknowledgement_preserves_newer_target_and_syncs_route() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for (provider, method) in [("OpenAI", "openai-oauth"), ("Claude", "claude-oauth")] {
            let mut app = provisional_facts_app("same-model");
            app.remote_session_facts_provisional = false;
            app.remote_provider_name = Some(provider.into());
            app.remote_provider_oauth_account_label = Some("personal".into());
            app.session.route_api_method = Some(format!("{method}@personal"));
            let target = crate::tui::AccountPickerAction::Switch {
                provider_id: provider.to_lowercase(),
                label: "latest".into(),
            };
            app.pending_account_switch_target = Some(target.clone());
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            for label in ["earlier", "latest", "latest"] {
                app.set_status_notice("Account switch requested");
                let event = serde_json::from_value(serde_json::json!({
                    "type": "model_changed",
                    "id": 0,
                    "model": "same-model",
                    "provider_name": provider,
                    "provider_oauth_account_label": label,
                    "resolved_credential": "oauth"
                }))
                .unwrap();
                // Repeating an already-active target still acknowledges success.
                if label == "latest" && app.pending_account_switch_target.is_none() {
                    app.pending_account_switch_target = Some(target.clone());
                }
                assert!(app.handle_server_event(event, &mut remote));
                assert_eq!(
                    app.session.route_api_method,
                    Some(format!("{method}@{label}"))
                );
                assert_eq!(
                    app.pending_account_switch_target.as_ref(),
                    if label == "earlier" {
                        Some(&target)
                    } else {
                        None
                    }
                );
                assert_eq!(app.status_notice(), Some(format!("Account → {label}")));
            }
        }
    });
}

#[test]
fn remote_oauth_identity_is_hydrated_without_a_saved_route_or_shared_email() {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for kind in ["history", "model_changed"] {
            let mut app = create_test_app();
            app.is_remote = true;
            app.session.route_api_method = None;
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            for label in [Some("solosystems"), Some("personal"), None] {
                let event = serde_json::from_value(serde_json::json!({
                    "type": kind,
                    "id": 0,
                    "session_id": "quota-identity-test",
                    "messages": [],
                    "model": "gpt-6.1-sol",
                    "provider_model": "gpt-6.1-sol",
                    "provider_name": "OpenAI",
                    "provider_oauth_account_label": label
                }))
                .unwrap();
                app.handle_server_event(event, &mut remote);
                assert_eq!(app.remote_provider_oauth_account_label.as_deref(), label);
                assert_eq!(
                    crate::tui::TuiState::startup_oauth_account_label(&app).as_deref(),
                    label
                );
                assert!(app.remote_provider_oauth_email.is_none());
                assert!(app.session.route_api_method.is_none());
            }
        }
    });
}

fn provisional_facts_app(model: &str) -> App {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("Claude".to_string());
    app.remote_provider_model = Some(model.to_string());
    app.remote_reasoning_effort = Some("medium".to_string());
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
    app.set_context_limit_and_sync_budget(1_000_000);
    app.remote_session_facts_provisional = true;
    app
}

const HOSTED_IDENTITY_MODEL: &str = "gpt-6.3-astra";

fn serverless_identity_event(id: u64, label: Option<&str>) -> crate::protocol::ServerEvent {
    use jcode_provider_core::ResolvedCredential;
    crate::protocol::ServerEvent::ModelChanged {
        id,
        model: HOSTED_IDENTITY_MODEL.into(),
        provider_name: Some("serverless".into()),
        error: None,
        provider_oauth_email: None,
        provider_oauth_account_label: label.map(str::to_owned),
        resolved_credential: Some(if label.is_some() {
            ResolvedCredential::Oauth
        } else {
            ResolvedCredential::ApiKey
        }),
        reasoning_effort: None,
        context_window: None,
    }
}

#[test]
fn serverless_live_identity_repaints_router_and_usage() {
    use crate::protocol::{ServerEvent, TurnIdentity};
    use crate::tui::info_widget::{AuthMethod, UsageProvider};
    use crate::tui::ui::{header, prepare};
    with_temp_jcode_home(|| {
        let _render = scroll_render_test_lock();
        let _env = EnvRestoreGuard::capture(["JCODE_SSH_REMOTE"]);
        crate::env::remove_var("JCODE_SSH_REMOTE");
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                prepare::set_prep_cache_enabled_for_tests(false);
                prepare::invalidate_header_prep_cache();
                header::set_test_logins(&[]);
                crate::usage::clear_remote_account_usage();
            }
        }
        let _reset = Reset;
        let mut app = provisional_facts_app(HOSTED_IDENTITY_MODEL);
        app.remote_provider_name = Some("serverless".into());
        app.remote_session_facts_provisional = false;
        app.remote_provider_oauth_account_label = Some("personal".into());
        app.session.route_api_method = Some("openai-oauth@personal".into());
        app.clear_remote_startup_phase();
        app.token_accounting.total_input_tokens = 42;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(180, 40)).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        prepare::set_prep_cache_enabled_for_tests(true);
        header::set_test_logins(&[
            ("openai", "personal", "alice@example.test"),
            ("openai", "work", "bob@example.test"),
        ]);
        let usage = |label, ratio| {
            let mut row = remote_account_fixture(label);
            row.five_hour_ratio = Some(ratio);
            row.primary_label = Some("5-hour".into());
            row
        };
        crate::usage::set_remote_account_usage(
            vec![],
            vec![usage("personal", 1.0), usage("work", 1.0)],
        );
        let identity = |turn_id| TurnIdentity {
            runtime_generation: "runtime".into(),
            turn_id,
        };
        let update = |turn_id, label| ServerEvent::TurnEvent {
            identity: identity(turn_id),
            event: Box::new(serverless_identity_event(0, label)),
        };
        app.handle_server_event(
            ServerEvent::TurnStarted {
                identity: identity(2),
            },
            &mut remote,
        );
        let overview = |app: &App| {
            let mut data = app.info_widget_data();
            data.usage_display_used = false;
            crate::tui::info_widget_overview::render_overview_usage(&data, 40)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let check_frame = |frame: &str, tag: &str, active: &str, auth: &str| {
            assert!(frame.contains(tag), "{frame}");
            let selected: Vec<_> = frame
                .lines()
                .filter(|line| line.trim_start().starts_with("> ") && line.contains("openai"))
                .collect();
            assert!(
                selected.last().is_some_and(|row| row.contains(active)),
                "{frame}"
            );
            assert!(frame.lines().last().unwrap().contains(auth), "{frame}");
        };
        // Exhaustion alone cannot establish service or switch to an API key.
        let prior = render_and_snap(&app, &mut terminal);
        assert!(!prior.contains("still serving via OAuth"));
        assert!(!app.handle_server_event(update(1, None), &mut remote));
        assert!(app.handle_server_event(update(2, Some("personal")), &mut remote));
        let first = render_and_snap(&app, &mut terminal);
        check_frame(&first, "oauth:openai", "a***e@example.test", "OAuth");
        assert!(first.contains("still serving via OAuth"), "{first}");
        assert!(overview(&app).contains("0% left"));

        app.usage_reset.openai_quota_rejected = true;
        let before = app.display_messages.len();
        assert!(app.handle_server_event(update(2, None), &mut remote));
        let api = render_and_snap(&app, &mut terminal);
        check_frame(&api, "api-key:openai", "API key", "API key");
        assert!(!api.contains("still serving via OAuth"));
        assert!(
            !api.contains("Serverless →") && !api.contains("metered API key"),
            "{api}"
        );
        assert_eq!(
            api.matches("Account router").count(),
            first.matches("Account router").count() + 1,
            "{api}"
        );
        // The access method must survive compaction on a normal split terminal.
        let mut split = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 32)).unwrap();
        let compact = render_and_snap(&app, &mut split);
        let footer = compact.lines().last().unwrap();
        assert!(
            footer.contains("API key OpenAI GPT-6.3 Astra") && !footer.contains("OAuth"),
            "{compact}"
        );
        assert_eq!(app.startup_oauth_account_label(), None);
        assert_eq!(app.kv_cache_account(), None);
        let data = app.info_widget_data();
        assert_eq!(data.auth_method, AuthMethod::OpenAIApiKey);
        assert_eq!(data.usage_info.unwrap().provider, UsageProvider::CostBased);
        assert!(overview(&app).contains("API key · 42 in + 0 out"));
        app.status_notice = None;
        assert!(!app.handle_server_event(update(2, None), &mut remote));
        assert!(app.status_notice.is_none());
        assert_eq!(app.display_messages.len(), before + 1);

        crate::usage::set_remote_account_usage(
            vec![],
            vec![usage("personal", 1.0), usage("work", 0.25)],
        );
        assert!(app.handle_server_event(update(2, Some("work")), &mut remote));
        let recovered = render_and_snap(&app, &mut terminal);
        check_frame(&recovered, "oauth:openai", "b***b@example.test", "OAuth");
        assert_eq!(app.info_widget_data().auth_method, AuthMethod::OpenAIOAuth);
        assert!(overview(&app).contains("75% left"));
        assert_eq!(
            app.session.route_api_method.as_deref(),
            Some("openai-oauth@personal")
        );
        assert_eq!(app.display_messages.len(), before + 2);
        assert!(app.handle_server_event(update(2, Some("personal")), &mut remote));
        assert!(!app.handle_server_event(update(2, Some("personal")), &mut remote));
        assert!(app.status_notice.is_none());
        let routes = &app.display_messages[before..];
        assert_eq!(routes.len(), 3);
        for (notice, key) in routes
            .iter()
            .zip(["openai-api", "openai:work", "openai:personal"])
        {
            assert_eq!(notice.title.as_deref(), Some("Account router"));
            assert_eq!(notice.content, key);
        }
        // Exercise a fresh body layout, not just the original cached rows.
        let mut resized =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(130, 52)).unwrap();
        let history = render_and_snap(&app, &mut resized);
        let markers: Vec<_> = history
            .lines()
            .filter(|row| row.trim_start().starts_with("> ") && row.contains("openai"))
            .collect();
        assert!(markers.len() >= 3, "{history}");
        for (row, expected) in
            markers
                .iter()
                .rev()
                .zip(["a***e@example.test", "b***b@example.test", "API key"])
        {
            assert!(row.contains(expected), "{history}");
        }
        assert!(
            !history.contains("Serverless →") && !history.contains("alice@example.test"),
            "{history}"
        );
    });
}

#[test]
fn serverless_live_identity_displays_the_response_not_the_model_pin() {
    use crate::protocol::{ServerEvent, TurnIdentity};
    with_temp_jcode_home(|| {
        let _render = scroll_render_test_lock();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = provisional_facts_app("unclassified-alias");
        app.remote_provider_name = Some("serverless".into());
        app.remote_session_facts_provisional = false;
        app.remote_provider_oauth_account_label = Some("personal".into());
        app.session.route_api_method = Some("openai-oauth@personal".into());
        app.clear_remote_startup_phase();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let turn = |turn_id| TurnIdentity {
            runtime_generation: "live".into(),
            turn_id,
        };
        let observe = |id, model: &str| ServerEvent::TurnEvent {
            identity: turn(id),
            event: Box::new(ServerEvent::UpstreamProvider {
                provider: "openai".into(),
                model: Some(model.into()),
                auth_method: Some(jcode_provider_core::ServingAuth::Oauth),
            }),
        };
        app.handle_server_event(ServerEvent::TurnStarted { identity: turn(3) }, &mut remote);
        assert!(app.handle_server_event(observe(3, "gpt-6.3-astra"), &mut remote));
        assert!(!app.handle_server_event(observe(2, "gpt-stale"), &mut remote));
        assert!(!app.handle_server_event(observe(3, "invalid\nmodel"), &mut remote));
        assert!(!app.handle_server_event(observe(3, "gpt-6.3-astra"), &mut remote));
        assert_eq!(app.remote_provider_name.as_deref(), Some("serverless"));
        assert_eq!(
            app.remote_provider_model.as_deref(),
            Some("unclassified-alias")
        );
        assert_eq!(
            app.session.route_api_method.as_deref(),
            Some("openai-oauth@personal")
        );
        assert!(app.display_messages.is_empty());
        for width in [32, 40, 60, 120] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 32)).unwrap();
            let frame = render_and_snap(&app, &mut terminal);
            let footer = frame.lines().last().unwrap();
            assert!(
                footer.contains("OAuth OpenAI GPT-6.3 Astra"),
                "{width}: {frame}"
            );
        }
        assert!(app.handle_server_event(serverless_identity_event(75, None), &mut remote));
        assert!(app.serving_route().is_none());
    });
}

#[test]
fn serverless_worker_overscroll_uses_the_transport_not_model_family_or_login_hint() {
    use crate::protocol::{ServerEvent, TurnIdentity};
    use jcode_provider_core::ServingAuth;
    with_temp_jcode_home(|| {
        let _render = scroll_render_test_lock();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = provisional_facts_app("gpt-6.3-astra");
        app.remote_provider_name = Some("serverless".into());
        app.remote_session_facts_provisional = false;
        app.remote_resolved_credential = None;
        app.clear_remote_startup_phase();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let identity = TurnIdentity {
            runtime_generation: "worker".into(),
            turn_id: 1,
        };
        app.handle_server_event(
            ServerEvent::TurnStarted {
                identity: identity.clone(),
            },
            &mut remote,
        );
        let report = |provider: &str, model: Option<&str>, auth_method| ServerEvent::TurnEvent {
            identity: identity.clone(),
            event: Box::new(ServerEvent::UpstreamProvider {
                provider: provider.into(),
                model: model.map(str::to_string),
                auth_method,
            }),
        };
        for (provider, method, expected) in [
            ("gemini", ServingAuth::ApiKey, "API key Gemini"),
            ("gemini", ServingAuth::Oauth, "OAuth Gemini"),
            ("Local", ServingAuth::NoAuth, "No auth Local"),
            (
                "openrouter",
                ServingAuth::ApiKey,
                "API key OpenRouter/Compute",
            ),
        ] {
            assert!(app.handle_server_event(
                report(provider, Some("gpt-7.1-echo"), Some(method)),
                &mut remote
            ));
            if provider == "openrouter" {
                assert!(app.handle_server_event(report("Compute", None, None), &mut remote));
            }
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 32)).unwrap();
            let frame = render_and_snap(&app, &mut terminal);
            let footer = frame.lines().last().unwrap();
            assert!(
                footer.contains(&format!("{expected} GPT-7.1 Echo")),
                "{footer}"
            );
            assert_eq!(app.remote_resolved_credential, None);
            assert_eq!(app.remote_provider_model.as_deref(), Some("gpt-6.3-astra"));
            assert_eq!(app.confirmed_serverless_account_key(), None);
            assert!(app.display_messages.is_empty());
        }
    });
}

#[test]
fn serverless_live_identity_preserves_control_acks() {
    with_temp_jcode_home(|| {
        let mut app = provisional_facts_app(HOSTED_IDENTITY_MODEL);
        app.remote_provider_name = Some("serverless".into());
        app.remote_session_facts_provisional = false;
        app.remote_model_switch_in_flight = true;
        app.pending_automatic_failover_request_id = Some(91);
        app.model_catalog_after_history = false;
        app.is_processing = true;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        assert!(app.handle_server_event(serverless_identity_event(0, None), &mut remote));
        assert_eq!(
            app.info_widget_data().auth_method,
            crate::tui::info_widget::AuthMethod::OpenAIApiKey
        );
        assert!(app.remote_model_switch_in_flight);
        assert_eq!(app.pending_automatic_failover_request_id, Some(91));
        assert!(!app.model_catalog_after_history);
        assert_eq!(app.remote_reasoning_effort.as_deref(), Some("medium"));
        assert!(
            app.handle_server_event(serverless_identity_event(91, Some("chosen")), &mut remote)
        );
        assert!(!app.remote_model_switch_in_flight);
        assert!(app.pending_automatic_failover_request_id.is_none());
        assert!(app.model_catalog_after_history);
        assert_eq!(app.startup_oauth_account_label().as_deref(), Some("chosen"));
        assert!(app.confirmed_serverless_account_key().is_none());
        assert!(app.session.route_api_method.is_none());
    });
}

#[test]
fn serverless_live_identity_survives_catalog_but_not_new_inference() {
    use crate::protocol::{ServerEvent, TurnIdentity};
    use jcode_provider_core::ResolvedCredential;
    with_temp_jcode_home(|| {
        let mut app = provisional_facts_app(HOSTED_IDENTITY_MODEL);
        app.remote_provider_name = Some("serverless".into());
        app.remote_session_id = Some("hosted-test".into());
        app.remote_session_facts_provisional = false;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let identity = |turn_id| TurnIdentity {
            runtime_generation: "runtime".into(),
            turn_id,
        };
        let update = |turn_id, label| ServerEvent::TurnEvent {
            identity: identity(turn_id),
            event: Box::new(serverless_identity_event(0, label)),
        };
        let history =
            |credential: Option<ResolvedCredential>, label: Option<&str>, server: Option<&str>| {
                serde_json::from_value(serde_json::json!({
                    "type": "history",
                    "id": 1,
                    "session_id": "hosted-test",
                    "server_name": server,
                    "messages": [],
                    "provider_model": HOSTED_IDENTITY_MODEL,
                    "provider_name": "serverless",
                    "resolved_credential": credential,
                    "provider_oauth_account_label": label
                }))
                .unwrap()
            };
        app.handle_server_event(
            ServerEvent::TurnStarted {
                identity: identity(1),
            },
            &mut remote,
        );
        assert!(app.handle_server_event(update(1, None), &mut remote));
        for event in [
            history(Some(ResolvedCredential::Oauth), Some("stale"), None),
            history(Some(ResolvedCredential::ApiKey), None, Some("daemon")),
        ] {
            app.handle_server_event(event, &mut remote);
            assert_eq!(
                app.confirmed_serverless_account_key().as_deref(),
                Some("openai-api")
            );
            assert!(app.startup_oauth_account_label().is_none());
        }
        app.handle_server_event(
            ServerEvent::TurnStarted {
                identity: identity(2),
            },
            &mut remote,
        );
        app.handle_server_event(
            history(Some(ResolvedCredential::Oauth), Some("stale"), None),
            &mut remote,
        );
        assert_eq!(app.confirmed_serverless_account_key(), None);
        assert_eq!(app.remote_resolved_credential, None);
        assert_eq!(app.startup_oauth_account_label(), None);
        app.status_notice = None;
        assert!(app.handle_server_event(update(2, None), &mut remote));
        assert!(
            app.status_notice.is_none(),
            "same credential is not a new switch"
        );
        assert!(app.handle_server_event(update(2, Some("work")), &mut remote));
        app.handle_server_event(history(None, None, None), &mut remote);
        assert_eq!(
            app.confirmed_serverless_account_key().as_deref(),
            Some("openai:work")
        );
        let mut withdrawal = update(2, None);
        if let ServerEvent::TurnEvent { event, .. } = &mut withdrawal
            && let ServerEvent::ModelChanged {
                resolved_credential,
                ..
            } = event.as_mut()
        {
            *resolved_credential = None;
        }
        app.pending_automatic_failover_request_id = Some(91);
        app.remote_model_switch_in_flight = true;
        assert!(app.handle_server_event(withdrawal, &mut remote));
        assert!(app.remote_model_switch_in_flight);
        assert_eq!(app.pending_automatic_failover_request_id, Some(91));
        assert_eq!(app.remote_resolved_credential, None);
        assert_eq!(app.confirmed_serverless_account_key(), None);
        assert!(app.handle_server_event(update(2, Some("work")), &mut remote));
        app.observe_serving_route("openai".into(), "gpt-5.4", None);
        app.begin_remote_kv_cache_request(App::kv_cache_request_signature(&[], &[], "", ""));
        assert!(app.serving_route().is_none());
        assert_eq!(app.startup_oauth_account_label(), None);
        assert!(app.handle_server_event(update(2, None), &mut remote));
        app.handle_server_event(
            ServerEvent::TurnEvent {
                identity: identity(2),
                event: Box::new(ServerEvent::RetryRollback { attempt: 2, max: 3 }),
            },
            &mut remote,
        );
        assert_eq!(app.remote_resolved_credential, None);
        assert_eq!(app.confirmed_serverless_account_key(), None);
        assert!(app.session.route_api_method.is_none());
    });
}

#[test]
fn provisional_session_facts_render_like_the_settled_line() {
    // The seeded facts must produce the same overscroll facts History would:
    // the server-resolved window, the credential chip, and the effort.
    let app = provisional_facts_app("claude-opus-5-5");
    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(data.context_limit, Some(1_000_000));
    assert_eq!(data.reasoning_effort.as_deref(), Some("medium"));
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::AnthropicOAuth
    );
}

#[test]
fn resume_model_changed_over_provisional_facts_is_not_announced() {
    let mut app = provisional_facts_app("claude-opus-5-5");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let before = app.display_messages.len();

    app.handle_server_event(
        crate::protocol::ServerEvent::ModelChanged {
            context_window: Some(1_000_000),
            id: 0,
            model: "claude-opus-5-5".to_string(),
            provider_name: Some("Claude".to_string()),
            error: None,
            provider_oauth_email: None,
            provider_oauth_account_label: None,
            resolved_credential: Some(jcode_provider_core::ResolvedCredential::Oauth),
            reasoning_effort: Some("medium".to_string()),
        },
        &mut remote,
    );

    assert!(!app.remote_session_facts_provisional);
    assert_eq!(app.context_limit, 1_000_000);
    assert_eq!(
        app.display_messages.len(),
        before,
        "confirming the hinted model must not print a 'Switched to model' line"
    );
}

#[test]
fn model_changed_after_facts_are_confirmed_is_announced() {
    let mut app = provisional_facts_app("claude-opus-5-5");
    app.remote_session_facts_provisional = false;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let before = app.display_messages.len();

    app.handle_server_event(
        crate::protocol::ServerEvent::ModelChanged {
            context_window: Some(200_000),
            id: 0,
            model: "claude-sonnet-4".to_string(),
            provider_name: Some("Claude".to_string()),
            error: None,
            provider_oauth_email: None,
            provider_oauth_account_label: None,
            resolved_credential: None,
            reasoning_effort: None,
        },
        &mut remote,
    );

    assert_eq!(app.display_messages.len(), before + 1);
    assert_eq!(app.context_limit, 200_000);
}

#[test]
fn configured_route_seeds_first_frame_facts_without_a_hint() {
    // No remembered hint (first launch, or the hint described another model):
    // the configured route alone fixes the provider, the pinned credential,
    // and the static window of a known model. Before, the raw route id leaked
    // into the status line as `Oauth:claude Opus 5.5` next to a 200k window.
    let _guard = crate::storage::lock_test_env();
    let prev = jcode_env::var_os("JCODE_MODEL");
    crate::env::set_var("JCODE_MODEL", "claude-oauth:claude-opus-5-5");
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_model = None;
    app.remote_provider_name = None;
    app.apply_configured_route_facts();
    match prev {
        Some(v) => crate::env::set_var("JCODE_MODEL", v),
        None => crate::env::remove_var("JCODE_MODEL"),
    }

    assert_eq!(
        app.remote_provider_model.as_deref(),
        Some("claude-opus-5-5")
    );
    assert_eq!(app.remote_provider_name.as_deref(), Some("claude"));
    assert_eq!(app.context_limit, 1_000_000);
    assert_eq!(
        app.remote_resolved_credential,
        Some(jcode_provider_core::ResolvedCredential::Oauth)
    );
    assert!(app.remote_session_facts_provisional);
    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::AnthropicOAuth
    );
}

#[test]
fn new_session_route_facts_ignore_ambient_active_provider_env() {
    // A client launched from inside another jcode (or after an earlier test
    // activated a provider) inherits `JCODE_ACTIVE_PROVIDER`. That must not
    // outrank the configured `JCODE_PROVIDER` for a brand-new session.
    let _guard = crate::storage::lock_test_env();
    let saved: Vec<_> = ["JCODE_MODEL", "JCODE_PROVIDER", "JCODE_ACTIVE_PROVIDER"]
        .into_iter()
        .map(|key| (key, jcode_env::var_os(key)))
        .collect();
    crate::env::set_var("JCODE_MODEL", "gpt-5.4");
    crate::env::set_var("JCODE_PROVIDER", "openai");
    crate::env::set_var("JCODE_ACTIVE_PROVIDER", "copilot");

    let app = App::new_for_remote(None);
    let provider = crate::tui::TuiState::provider_name(&app);

    for (key, value) in saved {
        match value {
            Some(value) => crate::env::set_var(key, value),
            None => crate::env::remove_var(key),
        }
    }
    assert_eq!(provider, "openai");
}

#[test]
fn header_shortens_wide_mcp_names_by_cells() {
    let mut app = create_test_app();
    // 22 characters, 29 cells.
    app.mcp_server_names = vec![("日本語サーバー".to_string(), 3)];
    for (width, expected) in [
        (40, "mcp: 日本語サーバー (3 tools)"),
        (25, "mcp: 1 servers"),
    ] {
        let lines = crate::tui::ui::header::build_header_lines(&app, width);
        assert!(
            lines.iter().any(|line| line.to_string() == expected),
            "{width}: {lines:?}"
        );
    }
}
