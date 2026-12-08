#[test]
fn oauth_login_progress_disclosure_and_success_preserve_history() {
    let mut app = create_test_app();
    app.push_display_message(DisplayMessage::system("Keep unrelated history"));
    let original = app.display_messages.len();
    app.handle_debug_command("login-progress-fixture");
    let index = app.display_messages.len() - 1;
    assert!(app.login_input_hint().unwrap().contains("not sent to AI"));
    assert!(
        !jcode_tui_messages::parse_collapsible_swarm_content(&app.display_messages[index].content)
            .unwrap()
            .expanded
    );
    assert!(app.toggle_swarm_message_expand(index));
    assert!(
        jcode_tui_messages::parse_collapsible_swarm_content(&app.display_messages[index].content)
            .unwrap()
            .expanded
    );
    assert!(app.toggle_swarm_message_expand(index));
    app.handle_debug_command("login-progress-exchange-fixture");
    assert!(app.login_input_hint().unwrap().contains("exchanging"));
    assert!(!app.display_messages[index].content.contains("https://"));
    app.handle_debug_command("login-progress-success-fixture");
    assert_eq!(app.display_messages.len(), original + 1);
    assert_eq!(
        app.display_messages[original - 1].content,
        "Keep unrelated history"
    );
    assert!(
        app.display_messages[index]
            .content
            .contains("login complete")
    );
    assert!(app.display_messages[index].title.is_none());
    assert!(app.pending_login.is_none());
    assert!(app.login_input_hint().is_none());
    assert!(!app.toggle_swarm_message_expand(index));
}

#[test]
fn oauth_login_progress_cancel_removes_expanded_url_and_button() {
    let mut app = create_test_app();
    app.handle_debug_command("login-progress-fixture");
    let index = app.display_messages.len() - 1;
    app.toggle_swarm_message_expand(index);
    app.set_input_for_test("/cancel");
    app.submit_input();
    assert_eq!(
        app.display_messages[index].content,
        "OpenAI login cancelled."
    );
    assert!(app.display_messages[index].title.is_none());
    assert!(app.pending_login.is_none());
    assert_eq!(app.status_notice().as_deref(), Some("Login cancelled"));
    assert!(!app.toggle_swarm_message_expand(index));
}

#[test]
fn oauth_login_progress_exchange_input_never_becomes_ai_prompt() {
    let mut app = create_test_app();
    app.handle_debug_command("login-progress-fixture");
    app.handle_debug_command("login-progress-exchange-fixture");
    let before = app.display_messages.len();
    let session_before = app.session.messages.len();
    app.set_input_for_test("http://localhost:1455/auth/callback?code=secret&state=secret");
    app.submit_input();
    assert_eq!(app.display_messages.len(), before);
    assert_eq!(app.session.messages.len(), session_before);
    assert!(matches!(
        app.pending_login,
        Some(PendingLogin::Exchanging { .. })
    ));
    assert!(!app.is_processing);
    app.set_input_for_test("/cancel");
    app.submit_input();
    assert!(matches!(
        app.pending_login,
        Some(PendingLogin::Exchanging { .. })
    ));
}

#[test]
fn oauth_login_progress_failure_replaces_card_and_clears_typed_callback() {
    let mut app = create_test_app();
    app.handle_debug_command("login-progress-fixture");
    let index = app.display_messages.len() - 1;
    app.toggle_swarm_message_expand(index);
    app.set_input_for_test("http://localhost:1455/auth/callback?code=secret");
    app.handle_login_completed(LoginCompleted {
        provider: "openai".to_string(),
        success: false,
        message: "Authorization denied".to_string(),
    });
    assert!(app.input.is_empty());
    assert!(app.pending_login.is_none());
    assert!(
        app.display_messages[index]
            .content
            .contains("Authorization denied")
    );
    assert!(
        app.display_messages[index]
            .content
            .contains("Retry /login openai")
    );
    assert!(!app.display_messages[index].content.contains("https://"));
    assert!(app.display_messages[index].title.is_none());
}

#[test]
fn oauth_login_progress_enter_shortcuts_cannot_queue_or_launch_credentials() {
    for alternate in [false, true] {
        for queue in [false, true] {
            let mut app = create_test_app();
            app.handle_debug_command("login-progress-fixture");
            app.handle_debug_command("login-progress-exchange-fixture");
            app.is_processing = true;
            app.queue_mode = queue;
            app.route_next_prompt_to_new_session = true;
            let before = app.display_messages.len();
            let session_before = app.session.messages.len();
            app.set_input_for_test("http://localhost:1455/auth/callback?code=secret&state=secret");
            if alternate {
                super::input::handle_alternate_enter(&mut app);
            } else {
                super::input::handle_enter(&mut app);
            }
            assert!(matches!(
                app.pending_login,
                Some(PendingLogin::Exchanging { .. })
            ));
            assert!(app.queued_messages.is_empty());
            assert!(app.interleave_message.is_none());
            assert_eq!(app.display_messages.len(), before);
            assert_eq!(app.session.messages.len(), session_before);
            assert!(
                app.route_next_prompt_to_new_session,
                "login must not consume or use prompt routing"
            );
        }
    }
}

#[test]
fn oauth_login_progress_foreign_completion_keeps_auth_input_captured() {
    let mut app = create_test_app();
    app.pending_login = Some(PendingLogin::ClaudeAccount {
        verifier: "fixture".to_string(),
        label: "fixture".to_string(),
        redirect_uri: None,
    });
    app.set_input_for_test("secret-claude-code");
    app.handle_login_completed(LoginCompleted {
        provider: "openai".to_string(),
        success: false,
        message: "Old OpenAI attempt failed".to_string(),
    });
    assert!(matches!(
        app.pending_login,
        Some(PendingLogin::ClaudeAccount { .. })
    ));
    assert_eq!(app.input, "secret-claude-code");
    assert!(app.login_input_hint().unwrap().contains("not sent to AI"));
}

#[test]
fn oauth_login_progress_preflight_is_honest_when_browser_and_listener_fail() {
    let mut app = create_test_app();
    app.show_openai_login_progress(
        "fixture",
        "https://example.invalid/sign-in",
        false,
        false,
        "Manual fallback",
    );
    let content = &app.display_messages.last().unwrap().content;
    assert!(content.contains("Open the sign-in link manually"));
    assert!(content.contains("local listener unavailable"));
    assert!(!content.contains("Browser launch requested"));
    assert!(!content.contains("callback received"));
}

#[test]
fn oauth_login_progress_real_frame_has_clickable_link_and_expand_button() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.handle_debug_command("login-progress-fixture");
    let index = app.display_messages.len() - 1;
    let backend = ratatui::backend::TestBackend::new(90, 36);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    let collapsed = render_and_snap(&app, &mut terminal);
    assert!(!collapsed.contains("client_id=jcode-fixture"));
    assert!(collapsed.contains("Login only:"));
    assert!(collapsed.contains("login>"));
    println!("Observed collapsed login frame:\n{collapsed}");
    let find = |terminal: &ratatui::Terminal<ratatui::backend::TestBackend>, needle: &str| {
        let buf = terminal.backend().buffer();
        for row in 0..buf.area().height {
            let line = (0..buf.area().width)
                .map(|col| buf[(col, row)].symbol())
                .collect::<String>();
            if let Some(byte) = line.find(needle) {
                return (
                    unicode_width::UnicodeWidthStr::width(&line[..byte]) as u16,
                    row,
                );
            }
        }
        panic!("missing {needle} in frame");
    };
    let (link_col, link_row) = find(&terminal, "Open OpenAI sign-in");
    assert_eq!(
        crate::tui::ui::oauth_login_link_message_from_screen(link_col + 2, link_row),
        Some(index)
    );
    let (col, row) = find(&terminal, "⊞");
    assert!(app.try_toggle_swarm_expand_at(col + 2, row));
    let expanded = render_and_snap(&app, &mut terminal);
    assert!(expanded.contains("client_id=jcode-fixture"));
    println!("Observed expanded login frame:\n{expanded}");
    let (col, row) = find(&terminal, "⊟");
    assert!(app.try_toggle_swarm_expand_at(col + 2, row));
    let collapsed = render_and_snap(&app, &mut terminal);
    assert!(!collapsed.contains("client_id=jcode-fixture"));
    app.handle_debug_command("login-progress-success-fixture");
    let success = render_and_snap(&app, &mut terminal);
    assert!(success.contains("OpenAI login complete"));
    assert!(!success.contains("⊞"));
    assert!(!success.contains("Open OpenAI sign-in"));
    assert!(!success.contains("Login only:"));
    println!("Observed successful login frame:\n{success}");
}

#[test]
fn oauth_login_progress_generalized_claude_and_device_code_cards() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.show_oauth_login_progress(
        "Claude login",
        "Claude",
        Some("work"),
        "https://claude.ai/oauth/authorize?state=secret-claude-state",
        true,
        true,
        "Paste callback code here · /cancel",
        "Manual Claude fallback details",
    );
    let index = app.display_messages.len() - 1;
    let backend = ratatui::backend::TestBackend::new(90, 36);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    let collapsed = render_and_snap(&app, &mut terminal);
    assert!(collapsed.contains("Open Claude sign-in"), "{collapsed}");
    assert!(!collapsed.contains("secret-claude-state"), "{collapsed}");

    let buf = terminal.backend().buffer();
    let (link_col, link_row) = (0..buf.area().height)
        .find_map(|row| {
            let line = (0..buf.area().width)
                .map(|col| buf[(col, row)].symbol())
                .collect::<String>();
            line.find("Open Claude sign-in").map(|byte| {
                (
                    unicode_width::UnicodeWidthStr::width(&line[..byte]) as u16,
                    row,
                )
            })
        })
        .expect("Claude sign-in link in frame");
    assert_eq!(
        crate::tui::ui::oauth_login_link_message_from_screen(link_col + 2, link_row),
        Some(index)
    );

    // Device-code card for Copilot shows Code: <CODE> and collapses details.
    let device_card = crate::tui::app::auth::auth_progress::encode_device_login_card(
        "GitHub",
        "https://github.com/login/device",
        Some("ABCD-1234"),
        false,
        true,
        "◌ Waiting for GitHub approval",
        "Type /cancel to abort",
        "Visit https://github.com/login/device and enter ABCD-1234\n\nQR block hidden",
    );
    app.upsert_login_progress_card("GitHub Copilot login", device_card);
    let rendered = render_and_snap(&app, &mut terminal);
    assert!(rendered.contains("Code: ABCD-1234"), "{rendered}");
    assert!(rendered.contains("Open GitHub sign-in"), "{rendered}");
    assert!(!rendered.contains("QR block hidden"), "{rendered}");
}

#[test]
fn oauth_login_progress_openai_device_fallback_updates_card_and_cancels_cleanly() {
    let mut app = create_test_app();
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    app.show_openai_login_progress(
        "default",
        "https://auth.openai.com/oauth/authorize?state=initial",
        false,
        false,
        "Manual fallback",
    );
    app.pending_login = Some(PendingLogin::OpenAiAccount {
        label: "default".to_string(),
        verifier: "v".to_string(),
        expected_state: "s".to_string(),
        redirect_uri: "http://localhost:1455/auth/callback".to_string(),
        device_fallback_cancelled: Some(std::sync::Arc::clone(&cancelled)),
    });

    let fallback_card = crate::tui::app::auth::auth_progress::encode_device_login_card(
        "OpenAI",
        "https://auth.openai.com/codex/device",
        Some("WXYZ-9876"),
        false,
        false,
        "◌ Waiting for OpenAI approval",
        "Paste callback URL here · /cancel",
        "Account: default\nEnter code WXYZ-9876",
    );
    app.handle_login_completed(crate::tui::app::LoginCompleted {
        provider: "openai_device_code".to_string(),
        success: false,
        message: fallback_card,
    });
    assert!(
        app.display_messages
            .last()
            .unwrap()
            .content
            .contains("Code: WXYZ-9876")
    );
    assert!(!cancelled.load(std::sync::atomic::Ordering::Acquire));

    let pending = app.pending_login.take().unwrap();
    app.handle_login_input(pending, "/cancel".to_string());
    assert!(cancelled.load(std::sync::atomic::Ordering::Acquire));
    assert!(app.pending_login.is_none());
    assert!(
        app.display_messages
            .last()
            .unwrap()
            .content
            .contains("OpenAI login cancelled.")
    );
}

#[test]
fn tui_auto_api_key_masks_secret_input_and_disambiguates_ambiguous_prefix() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.start_auto_api_key_login();
    assert!(matches!(app.pending_login, Some(PendingLogin::AutoApiKey)));
    assert!(app.login_input_is_secret());

    // Real rendered frame masks the typed API key so the secret body never leaks.
    app.input = "sk-or-v1-supersecret999988887777".to_string();
    app.cursor_pos = app.input.len();
    let backend = ratatui::backend::TestBackend::new(90, 24);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    let frame = render_and_snap(&app, &mut terminal);
    assert!(
        !frame.contains("supersecret"),
        "secret API key leaked into rendered frame:\n{frame}"
    );
    assert!(
        frame.contains("••••"),
        "expected masked bullets in rendered frame:\n{frame}"
    );

    // Commands like /cancel remain readable while secret input mode is active.
    app.input = "/cancel".to_string();
    app.cursor_pos = app.input.len();
    let cmd_frame = render_and_snap(&app, &mut terminal);
    assert!(
        cmd_frame.contains("/cancel"),
        "expected /cancel to remain readable in secret mode:\n{cmd_frame}"
    );

    // Submitting an ambiguous `sk-...` key opens provider disambiguation.
    let pending = app.pending_login.take().unwrap();
    app.handle_login_input(pending, "sk-abcdef12345678901234567890".to_string());
    assert!(matches!(
        app.pending_login,
        Some(PendingLogin::ApiKeyChooseProvider { ref candidates, .. })
            if candidates.iter().any(|c| *c == "openai-api")
                && candidates.iter().any(|c| *c == "deepseek")
    ));
}

#[test]
fn import_continue_reaches_ready_quality_first_openai_model() {
    use crate::external_auth::ExternalAuthReviewCandidate;
    use crate::tui::app::onboarding_flow::ImportReview;

    with_temp_jcode_home(|| {
        let legacy_auth = crate::auth::codex::legacy_auth_file_path().expect("legacy auth path");
        std::fs::create_dir_all(legacy_auth.parent().expect("legacy auth parent"))
            .expect("create legacy auth dir");
        std::fs::write(legacy_auth, r#"{"OPENAI_API_KEY":"sk-onboarding-test"}"#)
            .expect("seed importable Codex key");
        crate::auth::AuthStatus::invalidate_cache();

        // App construction performs synchronous runtime-backed setup, so build
        // it before entering the async test runtime to avoid nested `block_on`.
        mark_serverless_offer_answered();
        let mut app = quality_first_openai_test_app();
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        runtime.block_on(async {
            app.onboarding_flow = None;
            app.begin_onboarding_flow_at_login();
            let mut review = ImportReview::new(vec![ExternalAuthReviewCandidate::fixture(
                "OpenAI/Codex",
                "Codex auth.json",
            )])
            .unwrap();
            review.focus_summary_pill(crate::tui::app::onboarding_flow::SummaryPill::Continue);
            if let Some(flow) = app.onboarding_flow.as_mut() {
                flow.phase = OnboardingPhase::Login {
                    import: Some(review),
                };
            }

            let mut bus_rx = crate::bus::Bus::global().subscribe();
            assert!(app.handle_onboarding_continue_prompt_key(KeyCode::Enter));

            let login = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    if let Ok(crate::bus::BusEvent::LoginCompleted(login)) = bus_rx.recv().await {
                        break login;
                    }
                }
            })
            .await
            .expect("import completion event");
            assert!(
                login.success,
                "Continue should complete the approved import: {}",
                login.message
            );
            assert_eq!(
                login.provider, "openai-api",
                "import completion must preserve the concrete provider route"
            );
            assert!(
                app.onboarding_should_prefer_strongest_model(),
                "first-run import without explicit defaults should use global ranking"
            );

            crate::bus::Bus::global().publish(crate::bus::BusEvent::ProviderModelActivated {
                session_id: "other-fixture-session".into(),
                model: "foreign-fixture-model".into(),
                provider_key: None,
                message: "foreign fixture activation".into(),
                open_picker: false,
            });
            app.handle_login_completed(login);
            assert!(matches!(
                app.onboarding_phase(),
                Some(OnboardingPhase::StartChoice { .. })
            ));
            let own_session = app.session.id.clone();
            let (model, provider_key) =
                tokio::time::timeout(std::time::Duration::from_secs(4), async {
                    loop {
                        match bus_rx.recv().await {
                            Ok(crate::bus::BusEvent::ProviderModelActivated {
                                session_id,
                                model,
                                provider_key,
                                ..
                            }) if session_id == own_session => break (model, provider_key),
                            Ok(crate::bus::BusEvent::AuthCatalogRefreshReady) => {
                                app.finish_auth_catalog_refresh();
                            }
                            _ => {}
                        }
                    }
                })
                .await
                .expect("strongest model activation event");

            assert_eq!(model, jcode_provider_core::DEFAULT_OPENAI_MODEL);
            assert_eq!(provider_key.as_deref(), Some("openai-api"));
        });
    });
}

#[test]
fn test_tui_api_key_auth_refreshes_catalog_shows_diff_without_opening_picker() {
    ensure_test_jcode_home_if_unset();
    clear_persisted_test_ui_state();
    crate::tui::ui::clear_test_render_state_for_tests();

    let provider = AuthUxStateSpaceProvider {
        authed: StdArc::new(AtomicBool::new(false)),
        refreshes: StdArc::new(AtomicUsize::new(0)),
        model: StdArc::new(StdMutex::new("pre-auth-model".to_string())),
        set_model_requests: StdArc::new(StdMutex::new(Vec::new())),
        provider_id: "state-space",
        provider_label: "StateSpace",
        models: &["state-space-alpha", "state-space-beta"],
        include_wrong_profile_first: true,
        include_generic_profile_duplicate: false,
    };
    let refreshes = provider.refreshes.clone();
    let provider: Arc<dyn Provider> = Arc::new(provider);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;

    let mut bus_rx = crate::bus::Bus::global().subscribe();
    while bus_rx.try_recv().is_ok() {}
    {
        // Keep synthetic broadcasts out of other fixtures holding the env lock.
        let _noise_lock = crate::storage::lock_test_env();
        crate::bus::Bus::global().publish(crate::bus::BusEvent::ProviderModelActivated {
            session_id: "other-fixture-session".into(),
            model: "foreign-fixture-model".into(),
            provider_key: None,
            message: "foreign fixture activation".into(),
            open_picker: false,
        });
    }

    let _guard = rt.enter();
    app.start_openai_compatible_post_login_activation(
        "state-space".to_string(),
        "StateSpace".to_string(),
    );
    assert_eq!(
        app.status_notice(),
        Some("StateSpace: fetching models...".to_string())
    );
    assert!(
        app.inline_interactive_state.is_none(),
        "auth-triggered discovery should not open /model automatically"
    );

    let own_session = app.session.id.clone();
    let activation = rt.block_on(async {
        loop {
            match tokio::time::timeout(Duration::from_secs(2), bus_rx.recv()).await {
                Ok(Ok(event @ crate::bus::BusEvent::ProviderModelActivated { .. }))
                    if matches!(&event, crate::bus::BusEvent::ProviderModelActivated { session_id, .. } if session_id == &own_session) => break event,
                Ok(Ok(_)) => continue,
                other => panic!("expected ProviderModelActivated event, got {other:?}"),
            }
        }
    });
    assert_eq!(
        refreshes.load(Ordering::SeqCst),
        1,
        "auth completion must refresh the model catalog exactly once"
    );

    super::local::handle_bus_event(&mut app, Ok(activation));
    assert!(
        app.inline_interactive_state.is_none(),
        "activation completion should still not open /model automatically"
    );
    assert_eq!(app.session.model.as_deref(), Some("state-space-alpha"));
    let last = app.display_messages.last().expect("activation message");
    assert!(last.content.contains("Added models:"));
    assert!(last.content.contains("state-space-alpha"));
    assert!(last.content.contains("state-space-beta"));
    assert!(last.content.contains("Use /model"));
    assert!(!last.content.contains("model picker is open"));

    assert!(super::model_context::handle_model_command(
        &mut app,
        "/model state-space-beta"
    ));
    assert_eq!(app.session.model.as_deref(), Some("state-space-beta"));
    assert_eq!(
        app.status_notice(),
        Some("Model → state-space-beta".to_string())
    );
}
