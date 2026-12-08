#[test]
fn compacted_prompt_marker_hydrates_remote_stub_and_composer_numbering() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    app.is_remote = true;
    app.remote_session_id = Some("session_compacted_prompt_offset".into());
    app.session.messages.clear();
    app.session.compaction = None;
    for (marker, hidden) in [
        (
            "Earlier conversation compacted - 900 older historical messages hidden. Showing 64 of 964 compacted messages. Scroll to the top to load more. Hidden user prompts: 12.",
            12,
        ),
        (
            "Earlier conversation compacted - 964 historical messages hidden from the UI. Scroll to the top to load older history. Hidden user prompts: 14.",
            14,
        ),
        (
            "Earlier conversation compacted - showing all 964 compacted historical messages. Redraw may be slower while this view is open. Hidden user prompts: 0.",
            0,
        ),
    ] {
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let messages = vec![
            DisplayMessage::system(marker),
            DisplayMessage::user("previous prompt"),
            DisplayMessage::assistant("previous answer"),
            DisplayMessage::user("latest actual prompt"),
        ]
        .into_iter()
        .map(|message| crate::protocol::HistoryMessage {
            role: message.role,
            content: message.content,
            tool_calls: None,
            tool_data: None,
            response_stats: None,
        })
        .collect();
        assert!(app.handle_server_event(
            delta_history_event("session_compacted_prompt_offset", messages, None),
            &mut remote,
        ));
        assert_eq!(app.compacted_hidden_user_prompts(), hidden);
        assert_eq!(
            crate::tui::ui::input_ui::next_input_prompt_number(&app),
            hidden + 3
        );
        assert_eq!(
            app.display_user_message_count(),
            2,
            "cached count stays visible-only"
        );
    }
}

#[test]
fn ordinary_system_text_cannot_set_compacted_prompt_offset() {
    let mut app = create_test_app();
    app.replace_display_messages(vec![
        DisplayMessage::system("Not a compaction marker. Hidden user prompts: 452."),
        DisplayMessage::user("latest actual prompt"),
    ]);
    assert_eq!(app.compacted_hidden_user_prompts(), 0);
    assert_eq!(crate::tui::ui::input_ui::next_input_prompt_number(&app), 2);
}

#[test]
fn test_metadata_only_history_preserves_fast_restored_startup_state() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("create temp home");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    let session_id = "session_fast_resume_meta_42";
    let mut session = crate::session::Session::create_with_id(
        session_id.to_string(),
        None,
        Some("resume me".to_string()),
    );
    session.model = Some("gpt-5.4".to_string());
    session.append_stored_message(crate::session::StoredMessage {
        id: "msg-fast-resume".to_string(),
        role: crate::message::Role::Assistant,
        content: vec![crate::message::ContentBlock::Text {
            text: "restored locally before connect".to_string(),
            cache_control: None,
        }]
        .into(),
        display_role: None,
        timestamp: None,
        tool_duration_ms: None,
        token_usage: None,
    });
    session.save().expect("save fast resume session");

    let mut app = App::new_for_remote(Some(session_id.to_string()));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard_rt = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.handle_server_event(
        crate::protocol::ServerEvent::History {
            id: 1,
            session_id: session_id.to_string(),
            messages: vec![],
            messages_base_count: None,
            images_unchanged: false,
            images: vec![],
            provider_name: Some("openai".to_string()),
            provider_model: Some("gpt-5.4".to_string()),
            subagent_model: None,
            agent_model_overrides: Default::default(),
            autoreview_enabled: None,
            autojudge_enabled: None,
            available_models: vec![],
            available_model_routes: vec![],
            mcp_servers: vec![],
            skills: vec![],
            total_tokens: None,
            token_usage_totals: None,
            all_sessions: vec![session_id.to_string()],
            client_count: Some(1),
            is_canary: Some(false),
            server_version: None,
            server_name: None,
            server_icon: None,
            server_has_update: None,
            was_interrupted: None,
            reload_recovery: None,
            connection_type: Some("https".to_string()),
            status_detail: None,
            upstream_provider: None,
            provider_oauth_email: None,
            provider_oauth_account_label: None,
            resolved_credential: None,
            reasoning_effort: None,
            service_tier: None,
            available_service_tiers: None,
            compaction_mode: crate::config::CompactionMode::Reactive,
            activity: None,
            side_panel: crate::side_panel::SidePanelSnapshot::default(),
            applets: Default::default(),
        },
        &mut remote,
    );

    let assistant_messages: Vec<_> = app
        .display_messages()
        .iter()
        .filter(|m| m.role == "assistant")
        .collect();
    assert_eq!(assistant_messages.len(), 1);
    assert_eq!(
        assistant_messages[0].content,
        "restored locally before connect"
    );
    assert_eq!(app.remote_session_id.as_deref(), Some(session_id));
    assert_eq!(app.connection_type.as_deref(), Some("https"));

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[test]
fn test_duplicate_history_for_same_session_is_ignored_after_fast_path_restore() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.remote_session_id = Some("ses_fast_path".to_string());
    app.push_display_message(DisplayMessage::assistant(
        "local restored state".to_string(),
    ));
    remote.mark_history_loaded();

    app.handle_server_event(
        crate::protocol::ServerEvent::History {
            messages_base_count: None,
            images_unchanged: false,
            id: 1,
            session_id: "ses_fast_path".to_string(),
            messages: vec![crate::protocol::HistoryMessage {
                response_stats: None,
                role: "assistant".to_string(),
                content: "server history replay".to_string(),
                tool_calls: None,
                tool_data: None,
            }],
            images: vec![],
            provider_name: Some("claude".to_string()),
            provider_model: Some("claude-sonnet-4-20250514".to_string()),
            subagent_model: None,
            agent_model_overrides: Default::default(),
            autoreview_enabled: None,
            autojudge_enabled: None,
            available_models: vec![],
            available_model_routes: vec![],
            mcp_servers: vec![],
            skills: vec![],
            total_tokens: None,
            token_usage_totals: None,
            all_sessions: vec![],
            client_count: None,
            is_canary: None,
            reload_recovery: None,
            server_version: None,
            server_name: None,
            server_icon: None,
            server_has_update: None,
            was_interrupted: Some(true),
            connection_type: Some("websocket".to_string()),
            status_detail: None,
            upstream_provider: None,
            provider_oauth_email: None,
            provider_oauth_account_label: None,
            resolved_credential: None,
            reasoning_effort: None,
            service_tier: None,
            available_service_tiers: None,
            compaction_mode: crate::config::CompactionMode::Reactive,
            activity: None,
            side_panel: crate::side_panel::SidePanelSnapshot::default(),
            applets: Default::default(),
        },
        &mut remote,
    );

    let assistant_messages: Vec<_> = app
        .display_messages()
        .iter()
        .filter(|m| m.role == "assistant")
        .collect();
    assert_eq!(assistant_messages.len(), 1);
    assert_eq!(assistant_messages[0].content, "local restored state");
    assert_eq!(app.connection_type.as_deref(), Some("websocket"));
    assert!(app.queued_messages().is_empty());
    assert_eq!(app.hidden_queued_system_messages.len(), 1);
    assert!(app.hidden_queued_system_messages[0].contains("interrupted by a server reload"));
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.starts_with("Reload complete - continuing"))
    );
}

#[test]
fn test_compacted_history_marker_scroll_queues_lazy_load() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.replace_display_messages(vec![DisplayMessage::system(
        "Earlier conversation compacted - 128 historical messages hidden from the UI. Scroll to the top to load older history.",
    )]);

    let state = app.compacted_history_lazy_state();
    assert_eq!(state.total_messages, 128);
    assert_eq!(state.visible_messages, 0);
    assert_eq!(state.remaining_messages, 128);

    app.auto_scroll_paused = true;
    app.scroll_offset = 5;
    app.scroll_up(5);

    assert_eq!(app.scroll_offset, 0);
    assert_eq!(app.take_pending_compacted_history_load(), Some(64));
}

#[test]
fn test_local_compacted_history_marker_scroll_expands_from_session() {
    // Truncation only applies to genuinely large compacted prefixes: at least
    // 80 renderable messages AND more than 5 user turns (smaller histories are
    // always shown whole). Build 7 turns x 14 messages = 98 compacted
    // messages so the lazy-load path actually engages.
    let mut app = create_test_app();
    const TURNS: usize = 7;
    const MESSAGES_PER_TURN: usize = 14;
    for turn in 0..TURNS {
        app.session.add_message(
            crate::message::Role::User,
            vec![crate::message::ContentBlock::Text {
                text: format!("old prompt {turn}"),
                cache_control: None,
            }],
        );
        for reply in 0..(MESSAGES_PER_TURN - 1) {
            app.session.add_message(
                crate::message::Role::Assistant,
                vec![crate::message::ContentBlock::Text {
                    text: format!("old response {turn}-{reply}"),
                    cache_control: None,
                }],
            );
        }
    }
    let compacted_count = app.session.messages.len();
    app.session.add_message(
        crate::message::Role::User,
        vec![crate::message::ContentBlock::Text {
            text: "current prompt".to_string(),
            cache_control: None,
        }],
    );
    app.session.compaction = Some(
        crate::session::StoredCompactionState {
            summary_text: "old prompts and responses".to_string(),
            openai_encrypted_content: None,
            covers_up_to_turn: TURNS,
            original_turn_count: TURNS,
            compacted_count,
        }
        .into(),
    );

    let (rendered_messages, _images, _compacted_info) =
        crate::session::render_messages_and_images_with_compacted_history(&app.session, 0);
    let rendered = rendered_messages
        .into_iter()
        .map(|msg| DisplayMessage {
            role: msg.role,
            content: msg.content,
            tool_calls: msg.tool_calls,
            duration_secs: None,
            title: None,
            tool_data: msg.tool_data,
        })
        .collect();
    app.replace_display_messages(rendered);
    // total/remaining count *renderable* messages; the test session may carry
    // non-renderable bootstrap entries, so use the parsed marker as truth.
    let total = app.compacted_history_lazy_state().total_messages;
    assert!(
        total >= TURNS * MESSAGES_PER_TURN,
        "all added messages should be renderable, got total {total}"
    );
    assert_eq!(app.compacted_history_lazy_state().visible_messages, 0);
    assert_eq!(
        app.compacted_history_lazy_state().remaining_messages,
        total,
        "requesting 0 visible should hide the whole compacted prefix"
    );

    app.auto_scroll_paused = true;
    app.scroll_offset = 0;
    app.scroll_up(1);

    // Local sessions expand in place (no remote round-trip).
    assert_eq!(app.take_pending_compacted_history_load(), None);
    let state = app.compacted_history_lazy_state();
    assert!(
        state.visible_messages >= 64,
        "one chunk (turn-snapped) should be visible, got {}",
        state.visible_messages
    );
    assert_eq!(state.remaining_messages, total - state.visible_messages);
    // The newest old turn is in the visible window; the oldest is still hidden.
    assert!(
        app.display_messages()
            .iter()
            .any(|message| message.content == "old response 6-0")
    );
    assert!(
        !app.display_messages()
            .iter()
            .any(|message| message.content == "old prompt 0")
    );
}

#[test]
fn test_compacted_history_event_applies_expanded_window() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.is_remote = true;
    app.remote_session_id = Some("session_lazy_history".to_string());
    app.push_display_message(DisplayMessage::assistant("existing tail"));
    app.scroll_offset = 12;
    // Scrolling up to load older messages pauses tail-following. Background
    // prompt-history backfills while following the tail preserve that mode.
    app.auto_scroll_paused = true;

    let needs_redraw = app.handle_server_event(
        crate::protocol::ServerEvent::CompactedHistory {
            id: 8,
            session_id: "session_lazy_history".to_string(),
            messages: vec![
                crate::protocol::HistoryMessage {
                    response_stats: None,
                    role: "system".to_string(),
                    content: "Earlier conversation compacted - 64 older historical messages hidden. Showing 64 of 128 compacted messages. Scroll to the top to load more.".to_string(),
                    tool_calls: None,
                    tool_data: None,
                },
                crate::protocol::HistoryMessage {
                    response_stats: None,
                    role: "assistant".to_string(),
                    content: "older response".to_string(),
                    tool_calls: None,
                    tool_data: None,
                },
                crate::protocol::HistoryMessage {
                    response_stats: None,
                    role: "user".to_string(),
                    content: "current prompt".to_string(),
                    tool_calls: None,
                    tool_data: None,
                },
            ],
            images: vec![],
            compacted_total: 128,
            compacted_visible: 64,
            compacted_remaining: 64,
            compacted_hidden_prompts: 0,
        },
        &mut remote,
    );

    assert!(needs_redraw);
    assert_eq!(app.display_messages().len(), 3);
    assert_eq!(app.display_messages()[1].content, "older response");
    assert_eq!(app.display_messages()[2].content, "current prompt");
    assert!(app.auto_scroll_paused);
    assert_eq!(app.scroll_offset, 0);
    let state = app.compacted_history_lazy_state();
    assert_eq!(state.total_messages, 128);
    assert_eq!(state.visible_messages, 64);
    assert_eq!(state.remaining_messages, 64);
}

#[test]
fn test_remote_error_with_retry_after_keeps_pending_for_auto_retry() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.rate_limit_pending_message = Some(PendingRemoteMessage {
        jarvis_voice: false,
        content: "retry me".to_string(),
        images: vec![],
        is_system: false,
        system_reminder: None,
        auto_retry: false,
        retry_attempts: 0,
        retry_at: None,
    });
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;
    app.current_message_id = Some(9);

    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 9,
            message: "rate limited".to_string(),
            retry_after_secs: Some(3),
        },
        &mut remote,
    );

    assert!(!app.is_processing);
    assert!(matches!(app.status, ProcessingStatus::Idle));
    assert!(app.current_message_id.is_none());
    assert!(app.rate_limit_reset.is_some());
    assert!(app.rate_limit_pending_message.is_some());

    let last = app
        .display_messages()
        .last()
        .expect("missing rate-limit status message");
    assert_eq!(last.role, "system");
    assert!(last.content.contains("Will auto-retry in 3 seconds"));
}
#[test]
fn test_service_tier_reported_deduplicates_and_does_not_confirm_old_request() {
    use crate::tui::TuiState;
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.is_remote = true;
    app.remote_service_tier = Some("ultrafast".to_string());
    app.remote_service_tier_confirmation_pending = true;
    let before = app.display_messages().len();
    app.handle_server_event(
        crate::protocol::ServerEvent::ServiceTierReported {
            requested: Some("priority".to_string()),
            tier: "priority".to_string(),
        },
        &mut remote,
    );
    assert_eq!(app.display_messages().len(), before);
    for _ in 0..2 {
        app.handle_server_event(
            crate::protocol::ServerEvent::ServiceTierReported {
                requested: Some("ultrafast".to_string()),
                tier: "default".to_string(),
            },
            &mut remote,
        );
    }
    assert_eq!(app.display_messages().len(), before + 1);
    assert_eq!(app.remote_service_tier.as_deref(), Some("ultrafast"));
    let badge = app.info_widget_data().service_tier.unwrap();
    assert_eq!(badge, "default ← Ultrafast");
    assert!(!badge.contains("applied"));
    assert!(!badge.split_whitespace().any(|word| word == "confirmed"));
    assert!(
        app.display_messages()
            .last()
            .unwrap()
            .content
            .contains("Requested ultrafast, but provider reports default")
    );
    app.handle_server_event(
        crate::protocol::ServerEvent::ServiceTierReported {
            requested: Some("ultrafast".to_string()),
            tier: "ultrafast".to_string(),
        },
        &mut remote,
    );
    assert_eq!(app.display_messages().len(), before + 1);
    assert_eq!(
        app.info_widget_data().service_tier.as_deref(),
        Some("ultrafast")
    );
    assert_eq!(
        app.remote_reported_service_tier,
        Some((Some("ultrafast".into()), "ultrafast".into()))
    );
}

#[test]
fn test_service_tier_reported_match_notification_is_only_a_report() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.remote_service_tier = Some("ultrafast".into());
    app.remote_service_tier_confirmation_pending = true;
    app.handle_server_event(
        crate::protocol::ServerEvent::ServiceTierReported {
            requested: Some("ultrafast".into()),
            tier: "ultrafast".into(),
        },
        &mut remote,
    );
    let messages = app.display_messages();
    let message = &messages.last().unwrap().content;
    assert_eq!(message, "Provider reports service tier: ultrafast.");
    assert!(!message.contains("confirmed"));
    assert!(!message.contains("applied"));
}

#[test]
fn test_service_tier_reported_default_is_quiet_without_explicit_change() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let before = app.display_messages().len();
    app.handle_server_event(
        crate::protocol::ServerEvent::ServiceTierReported {
            requested: None,
            tier: "default".to_string(),
        },
        &mut remote,
    );
    assert_eq!(app.display_messages().len(), before);
}

#[test]
fn test_service_tier_reported_fast_alias_matches_and_badge_tracks_reports() {
    use crate::tui::TuiState;
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    app.is_remote = true;
    app.remote_service_tier = Some("fast".into());
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    assert_eq!(
        app.info_widget_data().service_tier.as_deref(),
        Some("Fast ?")
    );
    app.handle_server_event(
        crate::protocol::ServerEvent::ServiceTierReported {
            requested: Some("priority".into()),
            tier: "default".into(),
        },
        &mut remote,
    );
    let badge = app.info_widget_data().service_tier.unwrap();
    assert_eq!(badge, "default ← Fast");
    assert!(!badge.contains("applied"));
    assert!(!badge.split_whitespace().any(|word| word == "confirmed"));
    app.handle_server_event(
        crate::protocol::ServerEvent::ServiceTierReported {
            requested: Some("priority".into()),
            tier: "priority".into(),
        },
        &mut remote,
    );
    assert_eq!(app.info_widget_data().service_tier.as_deref(), Some("fast"));
    app.remote_service_tier = None;
    app.remote_reported_service_tier = None;
    app.remote_service_tier_confirmation_pending = true;
    assert_eq!(
        app.info_widget_data().service_tier.as_deref(),
        Some("Standard ?")
    );
    app.handle_server_event(
        crate::protocol::ServerEvent::ServiceTierReported {
            requested: None,
            tier: "default".into(),
        },
        &mut remote,
    );
    assert_eq!(app.info_widget_data().service_tier, None);
}

fn check_history_panel_snapshot(authoritative: bool, session_changed: bool) {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.remote_session_id = Some("ses_panel_catalog".to_string());
    app.set_side_panel_snapshot(crate::side_panel::SidePanelSnapshot {
        focus_revision: 7,
        focused_page_id: Some("second".to_string()),
        pages: ["first", "second"]
            .into_iter()
            .map(|id| crate::side_panel::SidePanelPage {
                id: id.to_string(),
                title: id.to_string(),
                file_path: String::new(),
                format: crate::side_panel::SidePanelPageFormat::Markdown,
                pdf_data: None,
                source: crate::side_panel::SidePanelPageSource::Managed,
                content: format!("# {id}"),
                updated_at_ms: 1,
            })
            .collect(),
    });
    app.remote_side_pane_images = vec![crate::session::RenderedImage {
        media_type: "image/png".to_string(),
        data: "restored-image-payload".to_string(),
        label: Some("restored image".to_string()),
        source: crate::session::RenderedImageSource::UserInput,
        anchor: None,
        history_message_index: None,
    }];
    let panels_before = app.side_panel.clone();
    let images_before = app.remote_side_pane_images.clone();
    // Exercise the same-session refresh after the initial restore has completed.
    remote.mark_history_loaded();
    let session_id = if session_changed {
        "ses_other"
    } else {
        "ses_panel_catalog"
    };
    let mut event = delta_history_event(session_id, vec![], None);
    if let crate::protocol::ServerEvent::History {
        is_canary,
        provider_name,
        provider_model,
        available_models,
        ..
    } = &mut event
    {
        // False still counts as a present identity field on full History.
        *is_canary = authoritative.then_some(false);
        *provider_name = Some("openai".to_string());
        *provider_model = Some("gpt-5.4".to_string());
        *available_models = vec!["gpt-5.4".to_string()];
    }
    app.handle_server_event(event, &mut remote);
    assert_eq!(app.remote_provider_model.as_deref(), Some("gpt-5.4"));
    if authoritative || session_changed {
        assert!(app.side_panel.pages.is_empty());
        assert!(app.side_panel.focused_page_id.is_none());
        assert!(app.remote_side_pane_images.is_empty());
    } else {
        assert_eq!(app.side_panel, panels_before);
        assert_eq!(app.remote_side_pane_images, images_before);
    }
}

#[test]
fn test_catalog_history_preserves_restored_panels_and_images() {
    check_history_panel_snapshot(false, false);
}

#[test]
fn test_authoritative_same_session_history_clears_panels_and_images() {
    check_history_panel_snapshot(true, false);
}

#[test]
fn test_session_switch_history_clears_panels_and_images() {
    check_history_panel_snapshot(false, true);
}

fn delta_history_event(
    session_id: &str,
    messages: Vec<crate::protocol::HistoryMessage>,
    messages_base_count: Option<usize>,
) -> crate::protocol::ServerEvent {
    crate::protocol::ServerEvent::History {
        messages_base_count,
        images_unchanged: false,
        id: 1,
        session_id: session_id.to_string(),
        messages,
        images: vec![],
        provider_name: None,
        provider_model: None,
        subagent_model: None,
        agent_model_overrides: Default::default(),
        autoreview_enabled: None,
        autojudge_enabled: None,
        available_models: vec![],
        available_model_routes: vec![],
        mcp_servers: vec![],
        skills: vec![],
        total_tokens: None,
        token_usage_totals: None,
        all_sessions: vec![],
        client_count: None,
        is_canary: None,
        reload_recovery: None,
        server_version: None,
        server_name: None,
        server_icon: None,
        server_has_update: None,
        was_interrupted: None,
        connection_type: None,
        status_detail: None,
        upstream_provider: None,
        provider_oauth_email: None,
        provider_oauth_account_label: None,
        resolved_credential: None,
        reasoning_effort: None,
        service_tier: None,
        available_service_tiers: None,
        compaction_mode: crate::config::CompactionMode::Reactive,
        activity: None,
        side_panel: crate::side_panel::SidePanelSnapshot::default(),
        applets: Default::default(),
    }
}

#[test]
fn test_delta_history_rebuilds_transcript_from_advertised_prefix() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let prefix = vec![
        DisplayMessage::user("hello".to_string()),
        DisplayMessage::assistant("hi there".to_string()),
    ];
    app.advertised_history_base = Some(crate::tui::app::AdvertisedHistoryBase {
        session_id: "ses_delta".to_string(),
        base: crate::protocol::HistoryBase {
            count: 2,
            fingerprint: 0,
            images_fingerprint: None,
            recent_messages: None,
        },
        prefix: Some(prefix),
        images: Some(vec![crate::session::RenderedImage {
            media_type: "image/png".to_string(),
            data: "local-image".to_string(),
            label: None,
            source: crate::session::RenderedImageSource::UserInput,
            anchor: None,
            history_message_index: None,
        }]),
    });
    let tail = vec![crate::protocol::HistoryMessage {
        response_stats: None,
        role: "assistant".to_string(),
        content: "new since reload".to_string(),
        tool_calls: None,
        tool_data: None,
    }];
    let mut event = delta_history_event("ses_delta", tail, Some(2));
    if let crate::protocol::ServerEvent::History {
        images_unchanged, ..
    } = &mut event
    {
        *images_unchanged = true;
    }
    app.handle_server_event(event, &mut remote);
    assert_eq!(app.remote_side_pane_images.len(), 1);
    assert_eq!(app.remote_side_pane_images[0].data, "local-image");
    let contents: Vec<_> = app
        .display_messages()
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(contents, vec!["hello", "hi there", "new since reload"]);
    assert!(app.advertised_history_base.is_none());
    assert!(remote.has_loaded_history());
}

#[test]
fn test_delta_history_without_prefix_requests_full_history() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.handle_server_event(
        delta_history_event("ses_delta", vec![], Some(5)),
        &mut remote,
    );
    assert!(app.idle_hibernation.history_reload_needed);
    assert!(!remote.has_loaded_history());
}

#[test]
fn prompt_history_live_peer_repeat_survives_restored_history_and_reload() {
    use crate::tui::app::prompt_history::load_from_path;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peer-recall.jsonl");
    let mut app = create_test_app();
    app.is_remote = true;
    app.prompt_history_scope.persistence_test_path = Some(path.clone());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.handle_server_event(
        delta_history_event(
            "peer-recall",
            vec![crate::protocol::HistoryMessage {
                role: "user".into(),
                content: "restored".into(),
                tool_calls: None,
                tool_data: None,
                response_stats: None,
            }],
            None,
        ),
        &mut remote,
    );
    assert_eq!(app.remote_session_id.as_deref(), Some("peer-recall"));
    assert_eq!(app.merged_prompt_history(), ["restored"]);
    for content in ["A", "B", "A"] {
        app.handle_server_event(
            crate::protocol::ServerEvent::PeerUserMessage {
                content: content.into(),
                session_id: Some("peer-recall".into()),
            },
            &mut remote,
        );
    }
    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(app.input, "A");
    assert_eq!(app.merged_prompt_history(), ["restored", "B", "A"]);
    drop(app);
    assert_eq!(load_from_path(&path), ["restored", "B", "A"]);
    drop(guard);
    let mut reopened = create_test_app();
    reopened.session.id = "peer-recall".into();
    reopened.prompt_history_scope.persistence_test_path = Some(path);
    reopened.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(reopened.input, "A");
    assert_eq!(reopened.merged_prompt_history(), ["restored", "B", "A"]);
}

fn exercise_peer_prompt_history_switch(clear: bool) {
    use crate::protocol::{Request, ServerEvent};
    use crate::tui::app::prompt_history::load_from_path;
    use tokio::io::AsyncBufReadExt;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for rejected in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let target = dir.path().join("target.jsonl");
        let expected_target = if clear {
            vec!["local target submission"]
        } else {
            vec!["target restored", "local target submission"]
        };
        let mut app = create_test_app();
        app.is_remote = true;
        app.prompt_history_scope.persistence_test_path = Some(source.clone());
        rt.block_on(async {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
            let history = |session, texts: &[&str]| {
                delta_history_event(
                    session,
                    texts
                        .iter()
                        .map(|text| crate::protocol::HistoryMessage {
                            role: "user".into(),
                            content: (*text).into(),
                            tool_calls: None,
                            tool_data: None,
                            response_stats: None,
                        })
                        .collect(),
                    None,
                )
            };
            app.handle_server_event(history("peer-source", &["peer-A", "peer-B"]), &mut remote);
            assert_eq!(app.merged_prompt_history(), ["peer-A", "peer-B"]);
            if clear {
                app.clear_session(&mut remote).await.unwrap();
            } else {
                app.resume_session(&mut remote, "peer-target")
                    .await
                    .unwrap();
            }
            let mut request = String::new();
            reader.read_line(&mut request).await.unwrap();
            let id = match serde_json::from_str::<Request>(&request).unwrap() {
                Request::Clear { id } if clear => id,
                Request::ResumeSession { id, session_id, .. } if !clear => {
                    assert_eq!(session_id, "peer-target");
                    id
                }
                other => panic!("unexpected switch request: {other:?}"),
            };
            app.handle_server_event(
                serde_json::from_value(serde_json::json!({
                    "type": "peer_user_message", "content": "peer-A", "session_id": "peer-source"
                }))
                .unwrap(),
                &mut remote,
            );
            app.record_prompt_history("local target submission");
            assert!(app.merged_prompt_history().is_empty());
            if rejected {
                app.handle_server_event(
                    ServerEvent::Error {
                        id,
                        message: "switch rejected".into(),
                        retry_after_secs: None,
                    },
                    &mut remote,
                );
                assert_eq!(app.remote_session_id.as_deref(), Some("peer-source"));
                assert_eq!(
                    app.merged_prompt_history(),
                    ["peer-B", "peer-A", "local target submission"]
                );
            } else {
                app.prompt_history_scope.persistence_test_path = Some(target.clone());
                app.handle_server_event(
                    ServerEvent::SessionId {
                        session_id: "peer-target".into(),
                    },
                    &mut remote,
                );
                assert_eq!(app.merged_prompt_history(), ["local target submission"]);
                app.handle_server_event(
                    history(
                        "peer-target",
                        if clear { &[] } else { &["target restored"] },
                    ),
                    &mut remote,
                );
                assert_eq!(app.merged_prompt_history(), expected_target);
                app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
                assert_eq!(app.input, "local target submission");
            }
        });
        drop(app);
        let expected_source = if rejected {
            vec!["peer-B", "peer-A", "local target submission"]
        } else {
            vec!["peer-B", "peer-A"]
        };
        assert_eq!(load_from_path(&source), expected_source);
        if rejected {
            assert!(!target.exists());
        } else {
            assert_eq!(load_from_path(&target), expected_target);
            let mut reopened = create_test_app();
            reopened.session.id = "peer-target".into();
            reopened.prompt_history_scope.persistence_test_path = Some(target);
            assert_eq!(reopened.merged_prompt_history(), expected_target);
            reopened
                .handle_key(KeyCode::Up, KeyModifiers::NONE)
                .unwrap();
            assert_eq!(reopened.input, "local target submission");
        }
        let mut reopened = create_test_app();
        reopened.session.id = "peer-source".into();
        reopened.prompt_history_scope.persistence_test_path = Some(source);
        assert_eq!(reopened.merged_prompt_history(), expected_source);
        reopened
            .handle_key(KeyCode::Up, KeyModifiers::NONE)
            .unwrap();
        assert_eq!(reopened.input, *expected_source.last().unwrap());
    }
}

#[test]
fn prompt_history_peer_stays_with_source_during_resume() {
    exercise_peer_prompt_history_switch(false);
}

#[test]
fn prompt_history_peer_stays_with_source_during_clear() {
    exercise_peer_prompt_history_switch(true);
}
