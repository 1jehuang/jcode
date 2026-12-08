use super::*;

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
