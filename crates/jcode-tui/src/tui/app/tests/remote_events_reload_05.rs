// Regression tests for issue #391: a queued message must survive a reload or
// disconnect that races the turn-end dispatch, staying queued until the turn
// naturally completes instead of silently disappearing.
//
// The drop happened when a queued follow-up had already been dequeued into an
// in-flight send. That in-flight shape lives only in
// `rate_limit_pending_message` as `is_system && !auto_retry`, which has no
// retry path: the tick resend requires a `rate_limit_reset` timestamp and the
// disconnect resend requires `auto_retry`. Both the disconnect handler and the
// reload snapshot must therefore fold it back into the queue.

#[test]
fn test_reload_soft_interrupt_recovery_preserves_order_across_verdict_groups() {
    use crate::protocol::ServerEvent;
    use crate::tui::backend::soft_interrupt_client_id;

    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for duplicate_content in [false, true] {
        let mut app = create_test_app();
        app.is_remote = true;
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();
        let first = "original request";
        let second = if duplicate_content {
            first
        } else {
            "correction"
        };
        app.track_pending_soft_interrupt(41, first.into());
        app.track_pending_soft_interrupt(42, second.into());
        app.track_pending_soft_interrupt(43, "final correction".into());
        app.queued_messages.push("later queued request".into());

        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        let (cancel_id, _) = app.soft_interrupt_recovery.unwrap();
        app.handle_server_event(
            ServerEvent::SoftInterruptsCancelled {
                id: cancel_id,
                // Deliberately reversed within the group, with the first send
                // in the other group because its receipt was lost on reload.
                cancelled: vec![soft_interrupt_client_id(43), soft_interrupt_client_id(42)],
                not_queued: vec![soft_interrupt_client_id(41)],
            },
            &mut remote,
        );
        assert_eq!(
            app.queued_messages,
            [first, second, "final correction", "later queued request"]
        );
        assert!(app.pending_soft_interrupts.is_empty());
        assert!(app.pending_soft_interrupt_requests.is_empty());
        assert!(app.sent_soft_interrupts.is_empty());
    }
}

#[test]
fn test_busy_automatic_continuation_waits_for_running_turn_without_retrying() {
    for auto_retry in [false, true] {
        let mut app = create_test_app();
        app.is_remote = true;
        app.auto_poke_incomplete_todos = false;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();
        rt.block_on(remote::begin_remote_send(
            &mut app,
            &mut remote,
            String::new(),
            vec![],
            true,
            Some("Continue the pending task".to_string()),
            auto_retry,
            2,
        ))
        .unwrap();
        let rejected_id = app.current_message_id.unwrap();
        let retry_reminder = app
            .rate_limit_pending_message
            .as_ref()
            .unwrap()
            .system_reminder
            .clone()
            .unwrap();
        assert!(retry_reminder.contains("Retry the interrupted execution"));
        assert!(retry_reminder.ends_with("Continue the pending task"));
        app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: rejected_id,
                message: "Already processing a message".to_string(),
                retry_after_secs: None,
                server_resumes: false,
            },
            &mut remote,
        );

        assert!(app.is_processing);
        assert!(app.current_message_id.is_none());
        assert!(app.rate_limit_pending_message.is_none());
        assert!(app.rate_limit_reset.is_none());
        assert_eq!(app.hidden_queued_system_messages, [retry_reminder.clone()]);
        assert!(!app.display_messages().iter().any(|m| m.role == "error"));
        assert!(app.pending_fallback_offer.is_none());

        // Real live activity clears the resume snapshot. That must not turn
        // the running turn into a synthetic startup send on the next event.
        app.handle_server_event(
            crate::protocol::ServerEvent::ReasoningDelta {
                text: "Still working".to_string(),
            },
            &mut remote,
        );
        assert!(app.remote_resume_activity.is_none());
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        rt.block_on(remote::handle_tick(&mut app, &mut remote));
        assert!(app.is_processing);
        assert!(app.current_message_id.is_none());
        assert_eq!(app.hidden_queued_system_messages, [retry_reminder.clone()]);

        app.handle_server_event(
            crate::protocol::ServerEvent::MessageEnd { stop_reason: None },
            &mut remote,
        );
        let ops = app.stream_buffer.flush();
        app.apply_stream_ops(ops);
        app.handle_server_event(crate::protocol::ServerEvent::Done { id: 0 }, &mut remote);
        assert!(
            !app.is_processing,
            "only real turn completion releases the queue"
        );
        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
        assert!(app.is_processing);
        assert!(app.hidden_queued_system_messages.is_empty());
        assert_eq!(
            app.rate_limit_pending_message
                .as_ref()
                .unwrap()
                .system_reminder
                .as_deref(),
            Some(retry_reminder.as_str())
        );
    }
}

#[test]
fn test_busy_rejection_restores_user_queued_followup() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.auto_poke_incomplete_todos = false;
    app.queued_messages.push("my follow-up".to_string());
    app.queued_message_images
        .push(("image/png".to_string(), "YWJj".to_string()));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    let queued_images = app.queued_message_images.clone();

    rt.block_on(remote::begin_remote_send(
        &mut app,
        &mut remote,
        "my follow-up".to_string(),
        queued_images,
        false,
        None,
        false,
        0,
    ))
    .unwrap();
    app.queued_messages.clear();
    app.queued_message_images.clear();
    let rejected_id = app.current_message_id.unwrap();

    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: rejected_id,
            message: "Already processing a message".to_string(),
            retry_after_secs: None,
            server_resumes: false,
        },
        &mut remote,
    );

    assert!(app.is_processing);
    assert_eq!(app.queued_messages, ["my follow-up"]);
    assert_eq!(app.queued_message_images.len(), 1);
    assert!(app.rate_limit_pending_message.is_none());
}

#[test]
fn test_external_stream_with_queued_followup_is_not_synthetic_startup() {
    let mut app = create_test_app();
    app.is_remote = true;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    app.queued_messages
        .push("Wait until this turn ends".to_string());
    app.handle_server_event(
        crate::protocol::ServerEvent::ReasoningDelta {
            text: "Working on the original task".to_string(),
        },
        &mut remote,
    );
    rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
    assert!(app.is_processing);
    assert!(app.current_message_id.is_none());
    assert_eq!(app.queued_messages(), &["Wait until this turn ends"]);
    assert!(app.rate_limit_pending_message.is_none());
}

#[test]
fn test_disconnect_recovers_inflight_queued_continuation_to_queue() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();

    // A queued follow-up was dequeued and handed to begin_remote_send: it now
    // lives only in rate_limit_pending_message with the queued-continuation
    // shape (is_system, no auto-retry, no scheduled reset).
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;
    app.current_message_id = Some(12);
    app.rate_limit_pending_message = Some(PendingRemoteMessage {
        jarvis_voice: false,
        content: "queued follow-up in flight".to_string(),
        images: vec![],
        is_system: true,
        system_reminder: Some("hidden reminder".to_string()),
        auto_retry: false,
        retry_attempts: 0,
        retry_at: None,
        overload_attempts: 0,
    });
    app.rate_limit_reset = None;

    let mut state = remote::RemoteRunState::default();
    remote::handle_disconnect(&mut app, &mut state, None);

    // The in-flight continuation must be back on the queue, not dropped.
    assert_eq!(app.queued_messages(), &["queued follow-up in flight"]);
    assert_eq!(app.hidden_queued_system_messages, vec!["hidden reminder"]);
    assert!(
        app.rate_limit_pending_message.is_none(),
        "recovered continuation must not linger as an unreachable pending message"
    );
}

#[test]
fn test_disconnect_still_clears_pending_for_non_queued_shapes() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();

    // A plain user message pending (not the queued-continuation shape) keeps
    // the old behavior when it cannot schedule a retry: exhausted attempts
    // clear it rather than re-queueing as a system continuation.
    app.is_processing = true;
    app.rate_limit_pending_message = Some(PendingRemoteMessage {
        jarvis_voice: false,
        content: "user retry message".to_string(),
        images: vec![],
        is_system: false,
        system_reminder: None,
        auto_retry: true,
        retry_attempts: u8::MAX,
        retry_at: None,
        overload_attempts: 0,
    });

    let mut state = remote::RemoteRunState::default();
    remote::handle_disconnect(&mut app, &mut state, None);

    assert!(
        app.queued_messages().is_empty(),
        "non-continuation pending shapes must not be converted into queued messages"
    );
}

#[test]
fn test_reload_keeps_overload_resend_budget() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let session_id = format!("test-overload-budget-reload-{}", std::process::id());
        app.rate_limit_pending_message = Some(PendingRemoteMessage {
            jarvis_voice: false,
            content: "explain the bug".to_string(),
            images: vec![],
            is_system: false,
            system_reminder: None,
            auto_retry: true,
            retry_attempts: 0,
            retry_at: None,
            overload_attempts: 2,
        });
        app.rate_limit_reset = Some(Instant::now() + Duration::from_secs(60));

        app.save_input_for_reload(&session_id);
        let restored =
            App::restore_input_for_reload(&session_id).expect("reload state should exist");
        let pending = restored
            .rate_limit_pending_message
            .expect("held turn must survive reload");
        assert_eq!(
            pending.overload_attempts, 2,
            "reload must not reset the overload resend budget"
        );
    });
}

#[test]
fn test_save_input_for_reload_persists_inflight_queued_continuation() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let session_id = format!("test-391-inflight-{}", std::process::id());

        // Simulate the reload racing the dispatch: one message still queued, one
        // already dequeued into the in-flight pending slot.
        app.queued_messages.push("still queued".to_string());
        app.rate_limit_pending_message = Some(PendingRemoteMessage {
            jarvis_voice: false,
            content: "dispatched but unfinished".to_string(),
            images: vec![],
            is_system: true,
            system_reminder: Some("hidden reminder".to_string()),
            auto_retry: false,
            retry_attempts: 0,
            retry_at: None,
            overload_attempts: 0,
        });
        app.rate_limit_reset = None;

        app.save_input_for_reload(&session_id);

        let restored =
            App::restore_input_for_reload(&session_id).expect("reload state should exist");
        assert_eq!(
            restored.queued_messages,
            vec!["dispatched but unfinished", "still queued"],
            "the in-flight continuation must be persisted at the front of the queue"
        );
        assert_eq!(
            restored.hidden_queued_system_messages,
            vec!["hidden reminder"]
        );
        assert!(
            restored.rate_limit_pending_message.is_none(),
            "the continuation must not also restore as an unreachable pending message"
        );
    });
}

#[test]
fn test_quota_hold_survives_reload_without_immediate_submission() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let reset = Instant::now() + Duration::from_secs(3600);
        app.rate_limit_reset = Some(reset);
        app.rate_limit_pending_message = Some(PendingRemoteMessage {
            jarvis_voice: false,
            content: "held user turn".to_string(),
            images: vec![("image/png".to_string(), "payload".to_string())],
            is_system: false,
            system_reminder: None,
            auto_retry: false,
            retry_attempts: 0,
            retry_at: None,
            overload_attempts: 0,
        });
        app.save_input_for_reload(&app.session.id);
        let restored = App::restore_input_for_reload(&app.session.id).unwrap();
        assert!(
            !restored.submit_on_restore,
            "quota holds must not become startup sends"
        );
        let mut reloaded = create_test_app();
        reloaded.apply_restored_reload_input(restored);
        assert!(reloaded.input.is_empty());
        assert!(reloaded.rate_limit_reset.unwrap() > Instant::now() + Duration::from_secs(3500));
        let pending = reloaded.rate_limit_pending_message.as_ref().unwrap();
        assert_eq!(pending.content, "held user turn");
        assert_eq!(
            pending.images,
            [("image/png".to_string(), "payload".to_string())]
        );
        assert!(!pending.auto_retry);
        assert_eq!(pending.retry_at, reloaded.rate_limit_reset);
    });
}

#[test]
fn test_reload_preserves_completed_confidence_spike_challenge() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let reload_session_id = format!("test-confidence-spike-reload-{}", std::process::id());
        app.todo_confidence_spike_challenged = true;
        app.save_input_for_reload(&reload_session_id);

        let restored = App::restore_input_for_reload(&reload_session_id)
            .expect("confidence challenge state should survive reload");
        let mut reloaded_app = create_test_app();
        reloaded_app.apply_restored_reload_input(restored);
        assert!(reloaded_app.todo_confidence_spike_challenged);

        crate::todo::save_todos(
            &reloaded_app.session.id,
            &[crate::todo::TodoItem {
                id: "todo-1".to_string(),
                content: "Validate release result".to_string(),
                status: "completed".to_string(),
                priority: "high".to_string(),
                confidence: Some(crate::todo::ConfidenceState::Verified),
                completion_confidence: Some(crate::todo::ConfidenceState::Verified),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: Vec::new(),
                confidence_history: vec![
                    crate::todo::ConfidenceState::Speculative,
                    crate::todo::ConfidenceState::Verified,
                ],
                ..Default::default()
            }],
        )
        .expect("save completed todo");

        crate::todo::save_goals(
            &reloaded_app.session.id,
            &[crate::todo::TodoGoal {
                delivery_state: Some(crate::todo::DeliveryState::Delivered),
                autonomy: Some(crate::todo::Autonomy::NecessaryFollowthrough),
                iteration_maturity: Some(crate::todo::IterationMaturity::OutcomeReached),
                feedback_loop_relevance: Some(crate::todo::FeedbackLoopRelevance::Representative),
                feedback_loop_coverage: Some(crate::todo::FeedbackLoopCoverage::MainPaths),
                feedback_loop_traceability: Some(crate::todo::FeedbackLoopTraceability::Complete),
                ..Default::default()
            }],
        )
        .expect("save passing goal");

        // Pin the default so the clean-cycle finish disarms rather than
        // re-arming; this test is about the spike-challenge flag, not the
        // default-on re-arm behavior.
        reloaded_app.auto_poke_default_on = false;
        assert!(reloaded_app.schedule_auto_poke_followup_if_needed());
        assert!(!reloaded_app.auto_poke_incomplete_todos);
        assert!(reloaded_app.todo_confidence_spike_challenged);
        assert_eq!(
            reloaded_app.queued_messages,
            vec![crate::todo::TODO_FINAL_RESPONSE_CONTINUATION_MESSAGE.to_string()]
        );
        assert!(reloaded_app.hidden_queued_system_messages.is_empty());
    });
}

#[test]
fn test_completion_gate_nudges_stop_after_budget_exhausted() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;

        // A completed todo with confidence below the gate threshold keeps the
        // completion gate failing on every check.
        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                id: "todo-1".to_string(),
                content: "Ship the fix".to_string(),
                status: "completed".to_string(),
                priority: "high".to_string(),
                confidence: Some(crate::todo::ConfidenceState::Speculative),
                completion_confidence: Some(crate::todo::ConfidenceState::Speculative),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: Vec::new(),
                confidence_history: vec![crate::todo::ConfidenceState::Speculative],
                ..Default::default()
            }],
        )
        .expect("save low-confidence completed todo");
        // Isolate the confidence retry budget from the ownership gate, which
        // deliberately does not retry unchanged assessments.
        crate::todo::save_goals(
            &app.session.id,
            &[crate::todo::TodoGoal {
                delivery_state: Some(crate::todo::DeliveryState::Delivered),
                autonomy: Some(crate::todo::Autonomy::NecessaryFollowthrough),
                iteration_maturity: Some(crate::todo::IterationMaturity::OutcomeReached),
                feedback_loop_relevance: Some(crate::todo::FeedbackLoopRelevance::Representative),
                feedback_loop_coverage: Some(crate::todo::FeedbackLoopCoverage::MainPaths),
                feedback_loop_traceability: Some(crate::todo::FeedbackLoopTraceability::Complete),
                ..Default::default()
            }],
        )
        .expect("save passing ownership assessment");

        // Each scheduled nudge consumes budget. Simulate the dispatch loop by
        // clearing the queued state between iterations (as if the turn ran and
        // the model made no todo progress).
        for attempt in 0..App::TODO_COMPLETION_GATE_MAX_ATTEMPTS {
            assert!(
                app.schedule_auto_poke_followup_if_needed(),
                "attempt {attempt} should still schedule a gate nudge"
            );
            app.queued_messages.clear();
            app.pending_queued_dispatch = false;
        }

        // Budget exhausted: the gate must stop scheduling and disarm auto-poke
        // instead of looping forever (observed live as one API call per ~5s).
        assert!(
            !app.schedule_auto_poke_followup_if_needed(),
            "exhausted gate must not schedule another nudge"
        );
        assert!(!app.auto_poke_incomplete_todos);
        assert!(!app.pending_queued_dispatch);
        assert!(app.queued_messages.is_empty());
        assert!(app.hidden_queued_system_messages.is_empty());
        assert_eq!(app.todo_completion_gate_attempts, 0);
    });
}

#[test]
fn low_ownership_is_gated_after_the_completed_todo_was_saved() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;

        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                id: "todo-1".to_string(),
                content: "Ship the complete workflow".to_string(),
                status: "completed".to_string(),
                priority: "high".to_string(),
                group: Some("release".to_string()),
                confidence: Some(crate::todo::ConfidenceState::Verified),
                completion_confidence: Some(crate::todo::ConfidenceState::Verified),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: Vec::new(),
                confidence_history: vec![crate::todo::ConfidenceState::Verified],
                ..Default::default()
            }],
        )
        .expect("save completed todo");

        crate::todo::save_goals(
            &app.session.id,
            &[crate::todo::TodoGoal {
                group: Some("release".to_string()),
                delivery_state: Some(crate::todo::DeliveryState::PartiallyDelivered),
                closed_feedback_loop: Some(crate::todo::FeedbackLoopState::Closed),
                feedback_loop: Some("run the end-to-end release check".to_string()),
                feedback_loop_relevance: Some(crate::todo::FeedbackLoopRelevance::Representative),
                feedback_loop_coverage: Some(crate::todo::FeedbackLoopCoverage::MainPaths),
                feedback_loop_traceability: Some(crate::todo::FeedbackLoopTraceability::Complete),
                autonomy: Some(crate::todo::Autonomy::NecessaryFollowthrough),
                iteration_maturity: Some(crate::todo::IterationMaturity::OutcomeReached),
                ..Default::default()
            }],
        )
        .expect("save low-ownership goal");

        assert!(app.schedule_auto_poke_followup_if_needed());
        assert!(app.pending_queued_dispatch);
        assert_eq!(app.queued_messages.len(), 1);
        assert!(app.queued_messages[0].contains("still undelivered"));

        let saved = crate::todo::load_todos(&app.session.id).expect("load saved todo");
        assert_eq!(saved[0].status, "completed");
    });
}

#[test]
fn remote_ownership_gate_is_not_evaluated_by_client() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        app.is_remote = true;
        let remote_session_id = format!("remote-ownership-{}", std::process::id());
        app.remote_session_id = Some(remote_session_id.clone());

        crate::todo::save_todos(
            &remote_session_id,
            &[crate::todo::TodoItem {
                id: "todo-1".to_string(),
                content: "Ship the complete workflow".to_string(),
                status: "completed".to_string(),
                priority: "high".to_string(),
                group: Some("release".to_string()),
                confidence: Some(crate::todo::ConfidenceState::Verified),
                completion_confidence: Some(crate::todo::ConfidenceState::Verified),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: Vec::new(),
                confidence_history: vec![crate::todo::ConfidenceState::Verified],
                ..Default::default()
            }],
        )
        .expect("save remote completed todo");
        crate::todo::save_goals(
            &remote_session_id,
            &[crate::todo::TodoGoal {
                group: Some("release".to_string()),
                delivery_state: Some(crate::todo::DeliveryState::Delivered),
                autonomy: Some(crate::todo::Autonomy::NecessaryFollowthrough),
                iteration_maturity: Some(crate::todo::IterationMaturity::OutcomeReached),
                feedback_loop_relevance: Some(crate::todo::FeedbackLoopRelevance::Representative),
                feedback_loop_coverage: Some(crate::todo::FeedbackLoopCoverage::MainPaths),
                feedback_loop_traceability: Some(crate::todo::FeedbackLoopTraceability::Complete),
                ..Default::default()
            }],
        )
        .expect("save remote goal assessment");

        assert!(!app.schedule_auto_poke_followup_if_needed());
        assert!(app.queued_messages.is_empty());
        assert!(!app.pending_queued_dispatch);
        assert!(app.auto_poke_incomplete_todos);
    });
}

fn save_unfinished_ownership_fixture(session_id: &str) {
    crate::todo::save_todos(
        session_id,
        &[crate::todo::TodoItem {
            id: "usb".to_string(),
            content: "Verify installer USB".to_string(),
            status: "completed".to_string(),
            confidence: Some(crate::todo::ConfidenceState::Verified),
            completion_confidence: Some(crate::todo::ConfidenceState::Verified),
            waiting_reason: None,
            requires_user_auth: None,
            waiting_on: Vec::new(),
            confidence_history: vec![crate::todo::ConfidenceState::Verified],
            ..Default::default()
        }],
    )
    .unwrap();
    crate::todo::save_goals(
        session_id,
        &[crate::todo::TodoGoal {
            difficulty: Some(crate::todo::Difficulty::Involved),
            delivery_state: Some(crate::todo::DeliveryState::PartiallyDelivered),
            autonomy: Some(crate::todo::Autonomy::NecessaryFollowthrough),
            iteration_maturity: Some(crate::todo::IterationMaturity::Improving),
            stopping_evidence: None,
            feedback_loop_relevance: Some(crate::todo::FeedbackLoopRelevance::Representative),
            feedback_loop_coverage: Some(crate::todo::FeedbackLoopCoverage::MainPaths),
            feedback_loop_traceability: Some(crate::todo::FeedbackLoopTraceability::Partial),
            ..Default::default()
        }],
    )
    .unwrap();
}

fn dispatch_ownership_followup(app: &mut App) {
    assert!(app.schedule_auto_poke_followup_if_needed());
    assert_eq!(app.queued_messages.len(), 1);
    assert!(app.queued_messages[0].starts_with(crate::todo::TODO_OWNERSHIP_CONTINUATION_MESSAGE));
    app.queued_messages.clear();
    app.pending_queued_dispatch = false;
}

#[test]
fn ownership_gate_stops_on_unchanged_assessment_without_claiming_success() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        app.todo_final_response_requested = false;
        save_unfinished_ownership_fixture(&app.session.id);
        let goals = crate::todo::load_goals(&app.session.id).unwrap();
        dispatch_ownership_followup(&mut app);
        for _ in 0..5 {
            assert!(!app.schedule_auto_poke_followup_if_needed());
        }
        assert_eq!(app.todo_completion_gate_attempts, 1);
        assert!(app.auto_poke_incomplete_todos);
        assert!(!app.todo_final_response_requested);
        assert!(app.queued_messages.is_empty());
        assert_eq!(crate::todo::load_goals(&app.session.id).unwrap(), goals);
    });
}

#[test]
fn ownership_gate_ignores_cosmetic_assessment_changes() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        save_unfinished_ownership_fixture(&app.session.id);
        dispatch_ownership_followup(&mut app);
        for attempt in 0..App::TODO_COMPLETION_GATE_MAX_ATTEMPTS + 1 {
            let mut goals = crate::todo::load_goals(&app.session.id).unwrap();
            goals[0].stopping_evidence =
                Some(format!("Checked available hardware, attempt {attempt}"));
            goals[0].feedback_loop = Some(format!("Read-back check wording revision {attempt}"));
            crate::todo::save_goals(&app.session.id, &goals).unwrap();
            assert!(!app.schedule_auto_poke_followup_if_needed());
            assert_eq!(app.todo_completion_gate_attempts, 1);
            assert!(app.queued_messages.is_empty());
        }
        assert!(app.auto_poke_incomplete_todos);
        assert!(!app.todo_final_response_requested);
    });
}

#[test]
fn ownership_gate_rechecks_actual_gap_changes_and_respects_budget() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        save_unfinished_ownership_fixture(&app.session.id);
        let mut previous_message = None;
        for attempt in 0..=App::TODO_COMPLETION_GATE_MAX_ATTEMPTS {
            let mut goals = crate::todo::load_goals(&app.session.id).unwrap();
            // Alternate a delivery gap with an iteration gap, not just wording.
            let delivery_gap = attempt % 2 == 0;
            goals[0].delivery_state = Some(if delivery_gap {
                crate::todo::DeliveryState::PartiallyDelivered
            } else {
                crate::todo::DeliveryState::Delivered
            });
            goals[0].iteration_maturity = Some(if delivery_gap {
                crate::todo::IterationMaturity::OutcomeReached
            } else {
                crate::todo::IterationMaturity::Improving
            });
            crate::todo::save_goals(&app.session.id, &goals).unwrap();
            if attempt == App::TODO_COMPLETION_GATE_MAX_ATTEMPTS {
                assert!(!app.schedule_auto_poke_followup_if_needed());
            } else {
                assert!(app.schedule_auto_poke_followup_if_needed());
                assert_eq!(app.queued_messages.len(), 1);
                let message = app.queued_messages.pop().unwrap();
                assert!(message.starts_with(crate::todo::TODO_OWNERSHIP_CONTINUATION_MESSAGE));
                assert_ne!(previous_message.as_ref(), Some(&message));
                previous_message = Some(message);
                app.pending_queued_dispatch = false;
            }
        }
        assert!(!app.auto_poke_incomplete_todos);
        assert!(app.queued_messages.is_empty());
    });
}

#[test]
fn scheduling_and_remote_done_accept_documented_stops_and_requested_only_results() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        for remote_done in [false, true] {
            for maturity in [
                crate::todo::IterationMaturity::ConstraintsExhausted,
                crate::todo::IterationMaturity::BudgetExhausted,
                crate::todo::IterationMaturity::PlateauConfirmed,
                crate::todo::IterationMaturity::OutcomeReached,
            ] {
                let mut app = create_test_app();
                app.auto_poke_incomplete_todos = true;
                app.auto_poke_default_on = false;
                app.is_remote = remote_done;
                let session_id = if remote_done {
                    let id = format!("ownership-accepted-{}", app.session.id);
                    app.remote_session_id = Some(id.clone());
                    id
                } else {
                    app.session.id.clone()
                };
                save_unfinished_ownership_fixture(&session_id);
                let mut goals = crate::todo::load_goals(&session_id).unwrap();
                goals[0].iteration_maturity = Some(maturity);
                goals[0].autonomy = Some(crate::todo::Autonomy::RequestedOnly);
                goals[0].stopping_evidence = Some(
                    "USB read-back passed. Target laptop is unavailable; no further check is possible.".into(),
                );
                // A partial outcome needs an explicit impossibility reason:
                // iteration stopping evidence alone does not retire delivery.
                // Requested-only success needs no additional ownership work.
                if maturity == crate::todo::IterationMaturity::OutcomeReached {
                    goals[0].delivery_state = Some(crate::todo::DeliveryState::Delivered);
                    goals[0].stopping_evidence = None;
                } else {
                    goals[0].cannot_complete = Some(
                        "The requested target-laptop check is impossible without the unavailable laptop."
                            .into(),
                    );
                }
                goals[0].difficulty = Some(crate::todo::Difficulty::Complex);
                crate::todo::save_goals(&session_id, &goals).unwrap();
                let mut remote = crate::tui::backend::RemoteConnection::dummy();
                for id in 42..44 {
                    if remote_done {
                        app.is_processing = true;
                        app.status = ProcessingStatus::Streaming;
                        app.current_message_id = Some(id);
                        app.handle_server_event(
                            crate::protocol::ServerEvent::Done { id },
                            &mut remote,
                        );
                    } else {
                        assert_eq!(app.schedule_auto_poke_followup_if_needed(), id == 42);
                    }
                    if id == 42 && !remote_done {
                        assert_eq!(
                            app.queued_messages,
                            vec![crate::todo::TODO_FINAL_RESPONSE_CONTINUATION_MESSAGE.to_string()]
                        );
                        assert!(app.pending_queued_dispatch);
                    } else {
                        assert!(app.queued_messages.is_empty());
                        assert!(!app.pending_queued_dispatch);
                    }
                    app.queued_messages.clear();
                    app.pending_queued_dispatch = false;
                }
                assert_eq!(app.auto_poke_incomplete_todos, remote_done);
                assert!(!app.todo_confidence_spike_challenged);
                assert!(app.hidden_queued_system_messages.is_empty());
                assert!(!app.display_messages().iter().any(|message| {
                    message
                        .content
                        .contains("Checking end-to-end ownership before finishing")
                }));
                assert_eq!(crate::todo::load_goals(&session_id).unwrap(), goals);
            }
        }
    });
}

#[test]
fn documented_iteration_stops_do_not_retire_partially_delivered_goals() {
    with_temp_jcode_home(|| {
        // Delivery follow-through is required even without quality reviews.
        write_test_config("[features]\ntodo_gate_digest = false\n");
        for maturity in [
            crate::todo::IterationMaturity::ConstraintsExhausted,
            crate::todo::IterationMaturity::BudgetExhausted,
            crate::todo::IterationMaturity::PlateauConfirmed,
        ] {
            let mut app = create_test_app();
            app.auto_poke_incomplete_todos = true;
            save_unfinished_ownership_fixture(&app.session.id);
            let mut goals = crate::todo::load_goals(&app.session.id).unwrap();
            goals[0].iteration_maturity = Some(maturity);
            goals[0].autonomy = Some(crate::todo::Autonomy::RequestedOnly);
            goals[0].stopping_evidence = Some(
                "The current approach stopped; the requested outcome is not yet delivered.".into(),
            );
            assert!(goals[0].cannot_complete.is_none());
            crate::todo::save_goals(&app.session.id, &goals).unwrap();

            assert!(app.schedule_auto_poke_followup_if_needed());
            assert_eq!(app.queued_messages.len(), 1);
            let message = app.queued_messages.pop().unwrap();
            assert!(message.starts_with(crate::todo::TODO_OWNERSHIP_CONTINUATION_MESSAGE));
            assert!(message.contains("the requested outcome is still undelivered"));
            app.pending_queued_dispatch = false;
            assert!(app.display_messages().iter().any(|message| {
                message
                    .content
                    .contains("Checking end-to-end ownership before finishing")
            }));
            assert_eq!(app.todo_completion_gate_attempts, 1);
            // An unchanged delivery gap gets one actionable nudge, not a loop
            // or a final-response handoff that falsely implies completion.
            assert!(!app.schedule_auto_poke_followup_if_needed());
            assert!(app.queued_messages.is_empty());
            assert!(!app.pending_queued_dispatch);
            assert!(!app.todo_final_response_requested);
            assert!(app.auto_poke_incomplete_todos);
            assert_eq!(app.todo_completion_gate_attempts, 1);
            assert_eq!(crate::todo::load_goals(&app.session.id).unwrap(), goals);
        }
    });
}

#[test]
fn ownership_gate_rearms_after_reopened_work_or_explicit_poke() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        save_unfinished_ownership_fixture(&app.session.id);
        dispatch_ownership_followup(&mut app);
        let mut todos = crate::todo::load_todos(&app.session.id).unwrap();
        todos[0].status = "in_progress".into();
        crate::todo::save_todos(&app.session.id, &todos).unwrap();
        assert!(app.schedule_auto_poke_followup_if_needed());
        app.queued_messages.clear();
        app.pending_queued_dispatch = false;
        todos[0].status = "completed".into();
        crate::todo::save_todos(&app.session.id, &todos).unwrap();
        dispatch_ownership_followup(&mut app);
        assert!(!app.schedule_auto_poke_followup_if_needed());
        super::commands::disable_auto_poke(&mut app);
        app.auto_poke_incomplete_todos = true;
        dispatch_ownership_followup(&mut app);
    });
}

#[test]
fn ownership_gate_survives_reload_and_is_scoped_to_session() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        save_unfinished_ownership_fixture(&app.session.id);
        dispatch_ownership_followup(&mut app);
        app.save_input_for_reload(&app.session.id);
        let restored = App::restore_input_for_reload(&app.session.id).unwrap();
        let mut reloaded = create_test_app();
        reloaded.session.id = app.session.id.clone();
        reloaded.auto_poke_incomplete_todos = true;
        reloaded.apply_restored_reload_input(restored);
        assert!(!reloaded.schedule_auto_poke_followup_if_needed());
        reloaded.session.id.push_str("-different-session");
        save_unfinished_ownership_fixture(&reloaded.session.id);
        dispatch_ownership_followup(&mut reloaded);
    });
}

#[test]
fn remote_done_does_not_repeat_ownership_notice() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.is_remote = true;
        app.remote_session_id = Some(format!("ownership-remote-{}", app.session.id));
        app.auto_poke_incomplete_todos = true;
        save_unfinished_ownership_fixture(app.remote_session_id.as_deref().unwrap());
        for id in 42..45 {
            app.is_processing = true;
            app.status = ProcessingStatus::Streaming;
            app.current_message_id = Some(id);
            app.handle_server_event(crate::protocol::ServerEvent::Done { id }, &mut remote);
            assert!(app.queued_messages.is_empty());
            app.queued_messages.clear();
            app.pending_queued_dispatch = false;
        }
        assert_eq!(
            app.display_messages()
                .iter()
                .filter(|message| {
                    message
                        .content
                        .contains("Checking end-to-end ownership before finishing")
                })
                .count(),
            0
        );
    });
}

#[test]
fn test_save_input_for_reload_removes_stale_file_when_state_is_empty() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let session_id = format!("test-391-stale-{}", std::process::id());

        // First reload snapshot holds a queued message.
        app.queued_messages.push("old queued".to_string());
        app.save_input_for_reload(&session_id);

        let path = crate::storage::jcode_dir()
            .expect("jcode dir")
            .join(format!("client-input-{}", session_id));
        assert!(path.exists(), "first save should write the reload file");

        // An empty save while the file is FRESH must preserve it: another client
        // attached to the same session may have just saved its own queued
        // messages during the same reload handoff.
        app.queued_messages.clear();
        app.save_input_for_reload(&session_id);
        assert!(
            path.exists(),
            "an empty save must not delete a fresh reload file (multi-client safety)"
        );

        // Backdate the file past the staleness window; now an empty save must
        // remove it so a long-stale queue cannot resurrect on a later restore.
        #[cfg(unix)]
        {
            let stale_age_secs = 400; // > 300s staleness cutoff
            let target = std::time::SystemTime::now() - Duration::from_secs(stale_age_secs);
            let since_epoch = target
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .expect("clock before epoch");
            let times = [
                libc::timespec {
                    tv_sec: since_epoch.as_secs() as libc::time_t,
                    tv_nsec: 0,
                },
                libc::timespec {
                    tv_sec: since_epoch.as_secs() as libc::time_t,
                    tv_nsec: 0,
                },
            ];
            let c_path = std::ffi::CString::new(path.to_str().expect("utf8 path")).expect("c path");
            let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), times.as_ptr(), 0) };
            assert_eq!(rc, 0, "backdating the reload file mtime should succeed");

            app.save_input_for_reload(&session_id);
            assert!(
                !path.exists(),
                "an empty save must remove a stale reload file so old queued messages cannot resurrect"
            );
        }
        #[cfg(not(unix))]
        {
            let _ = std::fs::remove_file(&path);
        }
    });
}

/// Repeated provider guardrail refusals must trip the circuit breaker and
/// disarm auto-poke instead of re-sending the refused request forever
/// (observed live: `[guardrail] ... refusal` alternating with
/// `Auto-poking: N incomplete todos` every ~7s, one refused API call each).
#[test]
fn test_repeated_guardrail_refusals_stop_auto_poke_loop() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();

        app.is_remote = true;
        app.auto_poke_incomplete_todos = true;

        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                id: "todo-1".to_string(),
                content: "Never-finishing task".to_string(),
                status: "in_progress".to_string(),
                priority: "high".to_string(),
                ..Default::default()
            }],
        )
        .expect("save incomplete todo");

        let run_refused_turn = |app: &mut App, remote: &mut _, id: u64| {
            app.is_processing = true;
            app.status = ProcessingStatus::Streaming;
            app.current_message_id = Some(id);
            app.handle_server_event(
                crate::protocol::ServerEvent::ProviderGuardrail {
                    stop_reason: Some("refusal".to_string()),
                    message: "Provider guardrail stopped the response (stop_reason: refusal)."
                        .to_string(),
                },
                remote,
            );
            app.handle_server_event(crate::protocol::ServerEvent::Done { id }, remote);
            // Simulate the queued poke actually dispatching before the next turn.
            app.queued_messages.clear();
            app.hidden_queued_system_messages.clear();
            app.pending_queued_dispatch = false;
        };

        // First refusal: still under budget, auto-poke may schedule again.
        run_refused_turn(&mut app, &mut remote, 1);
        assert!(
            app.auto_poke_incomplete_todos,
            "one refusal alone must not disarm auto-poke"
        );
        assert_eq!(app.consecutive_guardrail_stops, 1);

        // Second consecutive refusal: circuit breaker must trip.
        run_refused_turn(&mut app, &mut remote, 2);
        assert!(
            !app.auto_poke_incomplete_todos,
            "repeated refusals must disarm auto-poke"
        );
        assert!(
            app.queued_messages.is_empty(),
            "no poke follow-up may stay queued after the breaker trips"
        );
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.role == "system" && m.content.contains("refused")),
            "the user should be told why auto-poke stopped"
        );

        // A successful turn resets the streak once auto-poke is re-armed.
        commands::activate_auto_poke(&mut app);
        assert_eq!(app.consecutive_guardrail_stops, 0);
        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;
        app.current_message_id = Some(3);
        app.handle_server_event(crate::protocol::ServerEvent::Done { id: 3 }, &mut remote);
        assert_eq!(app.consecutive_guardrail_stops, 0);
        assert!(
            app.auto_poke_incomplete_todos,
            "a clean turn must keep auto-poke armed"
        );
    });
}

/// Legacy gate observations must never queue a digest or weak-point notice.
/// Normal completion still requests a final response and ends the poke cycle.
#[test]
fn test_gate_digest_is_disabled_at_turn_end() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;

        // Completed work with validated confidence satisfies the completion gate.
        // A stale observation must not delay the normal final-response handoff.
        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                id: "todo-1".to_string(),
                content: "Speed up the parser".to_string(),
                status: "completed".to_string(),
                priority: "high".to_string(),
                confidence: Some(crate::todo::ConfidenceState::Verified),
                completion_confidence: Some(crate::todo::ConfidenceState::Verified),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: Vec::new(),
                confidence_history: vec![
                    crate::todo::ConfidenceState::Validated,
                    crate::todo::ConfidenceState::Verified,
                ],
                ..Default::default()
            }],
        )
        .expect("save completed todo");

        crate::todo::save_goals(
            &app.session.id,
            &[crate::todo::TodoGoal {
                delivery_state: Some(crate::todo::DeliveryState::Delivered),
                autonomy: Some(crate::todo::Autonomy::NecessaryFollowthrough),
                iteration_maturity: Some(crate::todo::IterationMaturity::OutcomeReached),
                feedback_loop_relevance: Some(crate::todo::FeedbackLoopRelevance::Representative),
                feedback_loop_coverage: Some(crate::todo::FeedbackLoopCoverage::MainPaths),
                feedback_loop_traceability: Some(crate::todo::FeedbackLoopTraceability::Complete),
                ..Default::default()
            }],
        )
        .expect("save passing goal");

        // A point that was flagged during the turn and never resolved.
        crate::todo::append_gate_observations(
            &app.session.id,
            &[crate::todo::GateObservation {
                kind: crate::todo::GateObservationKind::IntentUnderstanding,
                group: None,
                state: Some(
                    crate::todo::IntentUnderstanding::Partial
                        .as_str()
                        .to_string(),
                ),
            }],
        )
        .expect("record observation");

        assert!(
            app.schedule_auto_poke_followup_if_needed(),
            "normal completion should still request the final response"
        );
        assert_eq!(
            app.queued_messages,
            vec![crate::todo::TODO_FINAL_RESPONSE_CONTINUATION_MESSAGE.to_string()]
        );
        assert!(!app.todo_gate_digest_delivered);
        assert!(app.display_messages().iter().all(|message| {
            !message
                .content
                .contains("double-check this turn's weak points")
        }));
        // Discarded without delivering a review.
        assert!(
            crate::todo::load_gate_observations(&app.session.id)
                .expect("reload")
                .is_empty()
        );

        // Simulate the final-response turn completing. No extra turn is queued.
        app.queued_messages.clear();
        app.pending_queued_dispatch = false;
        assert!(!app.schedule_auto_poke_followup_if_needed());
        assert!(app.queued_messages.is_empty());
        assert!(!app.todo_gate_digest_delivered);
    });
}

#[test]
fn test_gate_digest_explicit_opt_in_runs_once_before_completion() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                id: "digest-opt-in".into(),
                content: "Ship the fix".into(),
                status: "completed".into(),
                priority: "high".into(),
                completion_confidence: Some(crate::todo::ConfidenceState::Verified),
                ..Default::default()
            }],
        )
        .unwrap();
        let observations = [crate::todo::GateObservation {
            kind: crate::todo::GateObservationKind::IntentUnderstanding,
            group: None,
            state: Some("partial".into()),
        }];
        crate::todo::append_gate_observations(&app.session.id, &observations).unwrap();
        // /poke off still displays the completion report, but never sends a digest.
        app.auto_poke_incomplete_todos = false;
        app.auto_poke_default_on = false;
        assert!(!app.schedule_auto_poke_followup_if_needed());
        assert!(
            app.display_messages()
                .iter()
                .any(|message| message.title.as_deref() == Some("Todo completion"))
        );
        app.auto_poke_incomplete_todos = true;
        assert!(app.schedule_auto_poke_followup_if_needed());
        assert!(app.todo_gate_digest_delivered);
        assert_eq!(app.queued_messages.len(), 1);
        assert!(app.queued_messages[0].starts_with(crate::todo::TODO_GATE_DIGEST_PREFIX));
        assert!(
            crate::todo::load_gate_observations(&app.session.id)
                .unwrap()
                .is_empty()
        );
        app.queued_messages.clear();
        app.pending_queued_dispatch = false;
        // Repeated observations cannot buy another aggregate turn this cycle.
        crate::todo::append_gate_observations(&app.session.id, &observations).unwrap();
        assert!(app.schedule_auto_poke_followup_if_needed());
        assert_eq!(
            app.queued_messages,
            vec![crate::todo::TODO_FINAL_RESPONSE_CONTINUATION_MESSAGE.to_string()]
        );
        app.queued_messages.clear();
        app.pending_queued_dispatch = false;
        assert!(!app.schedule_auto_poke_followup_if_needed());
    });
}

// Regression: auto-poke is on by default (`features.auto_poke`), but the
// scheduler used to disarm it permanently the first time a turn ended with no
// todo list at all, and again whenever a cycle completed. In practice that
// meant the default-on feature switched itself off within the first few turns
// of every session and never poked again, which is exactly what the logs
// showed (`AUTO_POKE_DECISION action=disarm reason=no_todos` on nearly every
// session, followed by no pokes for the rest of the day).
include!("auto_poke_cycles.rs");

#[test]
fn peer_user_prompt_renders_as_user_message() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.handle_peer_user_message("can you show me what he sent?");
        assert!(
            app.display_messages()
                .iter()
                .any(|msg| msg.role == "user" && msg.content == "can you show me what he sent?")
        );
    });
}
