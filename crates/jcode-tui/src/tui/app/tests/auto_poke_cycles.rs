#[test]
fn legacy_related_directions_do_not_queue_a_turn_before_or_after_local_reload() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = false;
        app.auto_poke_default_on = false;
        let id = app.session.id.clone();
        crate::todo::save_todos(
            &id,
            &[crate::todo::TodoItem {
                id: "initial".into(),
                content: "Build".into(),
                status: "completed".into(),
                ..Default::default()
            }],
        )
        .unwrap();
        let mut plan = crate::todo::TodoPlan::default();
        plan.future_work.push(crate::todo::FutureDirection {
            name: "Verify readback".into(),
            relevance: crate::todo::IntentRelevance::Related,
            promoted_in: None,
        });
        crate::todo::save_plan(&id, &plan).unwrap();
        assert!(!app.schedule_turn_end_followups_after_response(true));
        app.auto_poke_default_on = true;
        app.auto_poke_incomplete_todos = true;
        assert!(!app.schedule_turn_end_followups_after_response(true));
        assert!(app.queued_messages.is_empty());
        assert!(!app.pending_queued_dispatch);
        app.save_input_for_reload(&id);
        let mut reloaded = create_test_app();
        reloaded.session.id = id.clone();
        reloaded.auto_poke_default_on = true;
        reloaded.auto_poke_incomplete_todos = true;
        reloaded.apply_restored_reload_input(App::restore_input_for_reload(&id).unwrap());
        assert!(!reloaded.schedule_turn_end_followups_after_response(true));
        assert!(reloaded.queued_messages.is_empty());
        assert!(!reloaded.pending_queued_dispatch);
    });
}

#[test]
fn default_auto_poke_rechecks_undelivered_goal_but_not_completed_confidence() {
    with_temp_jcode_home(|| {
        assert!(!crate::config::config().features.todo_gate_digest);
        for confidence in [
            crate::todo::ConfidenceState::Speculative,
            crate::todo::ConfidenceState::Verified,
        ] {
            let mut app = create_test_app();
            app.auto_poke_incomplete_todos = true;
            crate::todo::save_todos(
                &app.session.id,
                &[crate::todo::TodoItem {
                    id: "done".into(),
                    content: "Finished work".into(),
                    status: "completed".into(),
                    completion_confidence: Some(confidence),
                    confidence_history: vec![
                        crate::todo::ConfidenceState::Speculative,
                        crate::todo::ConfidenceState::Verified,
                    ],
                    ..Default::default()
                }],
            )
            .expect("save completed todo");
            crate::todo::save_goals(
                &app.session.id,
                &[crate::todo::TodoGoal {
                    delivery_state: Some(crate::todo::DeliveryState::Undelivered),
                    ..Default::default()
                }],
            )
            .expect("save weak ownership");
            assert!(app.schedule_auto_poke_followup_if_needed());
            assert_eq!(app.queued_messages.len(), 1);
            assert!(app.queued_messages[0].contains("still undelivered"));
            assert!(!app.todo_confidence_spike_challenged);
            assert_eq!(app.todo_completion_gate_attempts, 1);
            assert!(
                !app.display_messages()
                    .iter()
                    .any(|message| message.content.contains("Double-checking"))
            );
        }
    });
}

#[test]
fn paused_login_does_not_hide_an_independent_undelivered_goal() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                id: "login".into(),
                group: Some("account".into()),
                status: "pending".into(),
                requires_user_auth: Some(crate::todo::TodoUserAuth {
                    reason: "Only the user can log in".into(),
                }),
                ..Default::default()
            }],
        )
        .unwrap();
        crate::todo::save_goals(
            &app.session.id,
            &[crate::todo::TodoGoal {
                group: Some("offline".into()),
                delivery_state: Some(crate::todo::DeliveryState::PartiallyDelivered),
                ..Default::default()
            }],
        )
        .unwrap();
        assert!(app.schedule_turn_end_followups_after_response(true));
        assert_eq!(app.queued_messages.len(), 1);
        assert!(app.queued_messages[0].contains("offline"));
        app.queued_messages.clear();
        app.pending_queued_dispatch = false;
        assert!(!app.schedule_turn_end_followups_after_response(true));
        assert!(app.queued_messages.is_empty());
    });
}

#[test]
fn auto_poke_stays_armed_when_a_turn_has_no_todos() {
    with_temp_jcode_home(|| {
        assert!(!crate::config::config().features.todo_gate_digest);
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        app.auto_poke_default_on = true;

        assert!(
            !app.schedule_auto_poke_followup_if_needed(),
            "no todos means nothing to poke about this turn"
        );
        assert!(
            app.auto_poke_incomplete_todos,
            "a todo-free turn must not disable the default-on feature"
        );

        // Later work with incomplete todos must still be poked.
        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                id: "todo-1".to_string(),
                content: "Finish the thing".to_string(),
                status: "pending".to_string(),
                priority: "high".to_string(),
                confidence: Some(crate::todo::ConfidenceState::Plausible),
                ..Default::default()
            }],
        )
        .expect("save incomplete todo");

        assert!(
            app.schedule_auto_poke_followup_if_needed(),
            "incomplete todos on a later turn must still schedule a poke"
        );
    });
}

#[test]
fn local_two_tool_free_pokes_pause_until_a_new_prompt() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        app.start_visible_turn();
        let todos = [crate::todo::TodoItem {
            id: "deploy".into(),
            content: "Deploy".into(),
            status: "pending".into(),
            ..Default::default()
        }];
        crate::todo::save_todos(&app.session.id, &todos).unwrap();
        for _ in 0..2 {
            assert!(app.schedule_turn_end_followups_after_response(true));
            let messages = std::mem::take(&mut app.queued_messages);
            app.pending_queued_dispatch = false;
            app.start_queued_turn_timing(&messages);
            app.session.add_message(
                crate::message::Role::Assistant,
                vec![crate::message::ContentBlock::Text {
                    text: "Waiting for confirmation".into(),
                    cache_control: None,
                }],
            );
        }
        assert!(!app.schedule_turn_end_followups_after_response(true));
        assert!(app.queued_messages.is_empty());
        assert!(!app.pending_queued_dispatch);
        assert_eq!(
            app.display_messages().last().unwrap().content,
            crate::todo::TOOL_FREE_POKE_NOTICE
        );
        assert!(app.auto_poke_incomplete_todos);
        app.start_queued_turn_timing(&["continue".into()]);
        assert!(app.schedule_turn_end_followups_after_response(true));
    });
}

#[test]
fn auto_poke_continues_for_unchanged_todos() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        let pending = |content: &str| crate::todo::TodoItem {
            id: "todo-1".to_string(),
            content: content.to_string(),
            status: "pending".to_string(),
            priority: "high".to_string(),
            confidence: Some(crate::todo::ConfidenceState::Plausible),
            ..Default::default()
        };

        crate::todo::save_todos(&app.session.id, &[pending("Wait for worker")]).expect("save");
        assert!(app.schedule_auto_poke_followup_if_needed());

        // Simulate dispatch and completion of the automatically poked turn.
        app.queued_messages.clear();
        app.pending_queued_dispatch = false;
        for _ in 0..20 {
            assert!(app.schedule_auto_poke_followup_if_needed());
            let notice = &app.display_messages().last().unwrap().content;
            assert!(notice.contains("/poke off") && !notice.contains("left"));
            app.queued_messages.clear();
            app.pending_queued_dispatch = false;
        }

        crate::todo::save_todos(&app.session.id, &[pending("Review worker result")])
            .expect("update");
        assert!(
            app.schedule_auto_poke_followup_if_needed(),
            "changing the todo list must re-arm the automatic nudge"
        );
        app.queued_messages.clear();
        app.pending_queued_dispatch = false;
        crate::todo::save_todos(&app.session.id, &[]).expect("finish cycle");
        assert!(!app.schedule_auto_poke_followup_if_needed());
        crate::todo::save_todos(&app.session.id, &[pending("Review worker result")])
            .expect("start equivalent new cycle");
        assert!(
            app.schedule_auto_poke_followup_if_needed(),
            "an equivalent todo in a new cycle must receive one fresh nudge"
        );
    });
}

#[test]
fn completed_cycle_rearms_auto_poke_only_when_default_on() {
    with_temp_jcode_home(|| {
        let completed = |id: &str| crate::todo::TodoItem {
            id: id.to_string(),
            content: "Done".to_string(),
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
        };

        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        app.auto_poke_default_on = true;
        crate::todo::save_todos(&app.session.id, &[completed("todo-1")]).expect("save");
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
        assert!(app.schedule_auto_poke_followup_if_needed());
        assert_eq!(
            app.queued_messages,
            vec![crate::todo::TODO_FINAL_RESPONSE_CONTINUATION_MESSAGE.to_string()]
        );
        app.queued_messages.clear();
        app.pending_queued_dispatch = false;
        assert!(!app.schedule_auto_poke_followup_if_needed());
        assert!(
            app.auto_poke_incomplete_todos,
            "default-on auto-poke should cover the next batch of work too"
        );

        // The final handoff must stay latched across a client reload too.
        app.save_input_for_reload(&app.session.id);
        let restored = App::restore_input_for_reload(&app.session.id)
            .expect("final handoff should survive reload");
        let mut reloaded = create_test_app();
        reloaded.session.id = app.session.id.clone();
        reloaded.auto_poke_incomplete_todos = true;
        reloaded.auto_poke_default_on = true;
        reloaded.apply_restored_reload_input(restored);
        assert_eq!(
            reloaded.final_response_todo_fingerprint,
            app.final_response_todo_fingerprint
        );
        assert!(reloaded.todo_final_response_requested);
        app = reloaded;

        // An overdue timed review alone must not restart finished work.
        let review_path = crate::storage::jcode_dir()
            .expect("jcode home")
            .join("todos")
            .join(format!("{}-review-state.json", app.session.id));
        crate::storage::write_json_fast(
            &review_path,
            &serde_json::json!({
                "cycle_started_at": "2020-01-01T00:00:00Z",
                "review_delivered": false,
            }),
        )
        .expect("age review");

        // A late observation must not resurrect gates after the final answer,
        // even when the scheduler is called repeatedly with the same todo state.
        crate::todo::append_gate_observations(
            &app.session.id,
            &[crate::todo::GateObservation {
                kind: crate::todo::GateObservationKind::IntentUnderstanding,
                group: None,
                state: Some("uncertain".to_string()),
            }],
        )
        .expect("record late observation");
        for _ in 0..3 {
            assert!(!app.schedule_auto_poke_followup_if_needed());
            assert!(app.queued_messages.is_empty());
            assert!(!app.pending_queued_dispatch);
        }

        // Rewriting identical data is not a new cycle either.
        crate::todo::save_todos(&app.session.id, &[completed("todo-1")]).expect("save");
        assert!(!app.schedule_auto_poke_followup_if_needed());

        assert!(
            crate::todo::take_long_session_review_if_due(&app.session.id)
                .expect("the final-response guard must not consume the timed review")
        );

        // A real todo change re-arms the quality checks and final handoff.
        let mut changed = completed("todo-1");
        changed.completion_confidence = Some(crate::todo::ConfidenceState::Plausible);
        crate::todo::save_todos(&app.session.id, &[changed]).expect("save changed todo");
        assert!(app.schedule_auto_poke_followup_if_needed());
        // Default-off quality reviews must not buy a validation turn.
        assert_eq!(
            app.queued_messages,
            vec![crate::todo::TODO_FINAL_RESPONSE_CONTINUATION_MESSAGE.to_string()]
        );
        assert!(app.todo_final_response_requested);
        app.queued_messages.clear();
        app.pending_queued_dispatch = false;
        crate::todo::save_todos(&app.session.id, &[completed("todo-1")]).expect("save validated");
        assert!(app.schedule_auto_poke_followup_if_needed());
        assert_eq!(
            app.queued_messages,
            vec![crate::todo::TODO_FINAL_RESPONSE_CONTINUATION_MESSAGE.to_string()]
        );

        // An explicit /poke off must stick.
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        app.auto_poke_default_on = true;
        crate::tui::app::commands::disable_auto_poke(&mut app);
        crate::todo::save_todos(&app.session.id, &[completed("todo-2")]).expect("save");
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
        app.auto_poke_incomplete_todos = true; // pretend a stale arm survived
        app.todo_final_response_requested = true; // final handoff already delivered
        assert!(!app.schedule_auto_poke_followup_if_needed());
        assert!(
            !app.auto_poke_incomplete_todos,
            "/poke off must not be undone by the default-on re-arm"
        );
    });
}

#[test]
fn peer_auto_poke_is_shown_and_suppresses_duplicate_local_poke() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.auto_poke_incomplete_todos = true;
        app.auto_poke_default_on = true;
        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                id: "todo-1".to_string(),
                content: "Send the email".to_string(),
                status: "pending".to_string(),
                priority: "high".to_string(),
                confidence: Some(crate::todo::ConfidenceState::Plausible),
                ..Default::default()
            }],
        )
        .expect("save incomplete todo");

        let poke = crate::todo::build_auto_poke_message(1);
        let owner = app.session.id.clone();
        app.is_remote = true;
        app.set_remote_prompt_history_session(&owner);
        app.handle_peer_user_message(Some(&owner), &poke);

        assert!(
            app.display_messages()
                .iter()
                .any(|msg| msg.role == "system" && msg.content.contains("1 incomplete todo")),
            "a poke sent by another window must be shown here too"
        );
        assert!(
            !app.display_messages().iter().any(|msg| msg.role == "user"),
            "a peer poke must not render as a user prompt"
        );
        assert!(
            !app.schedule_auto_poke_followup_if_needed(),
            "this window must not re-poke the same open work a peer already poked"
        );
    });
}

#[test]
fn stale_incomplete_todo_poke_is_dropped_once_todos_are_done() {
    with_temp_jcode_home(|| {
        let app = create_test_app();
        let done = crate::todo::TodoItem {
            id: "todo-1".to_string(),
            content: "Ship it".to_string(),
            status: "completed".to_string(),
            priority: "high".to_string(),
            ..Default::default()
        };
        crate::todo::save_todos(&app.session.id, &[done.clone()]).expect("save");
        let mut pending = done.clone();
        pending.status = "pending".to_string();
        let poke = crate::todo::build_actionable_poke_message(&[pending]);

        let mut queued = vec![poke.clone(), "real follow-up".to_string()];
        super::commands::drop_stale_incomplete_todo_pokes(&app, &mut queued);
        assert_eq!(queued, vec!["real follow-up".to_string()]);

        let mut gated = vec![crate::todo::TODO_FINAL_RESPONSE_CONTINUATION_MESSAGE.to_string()];
        super::commands::drop_stale_incomplete_todo_pokes(&app, &mut gated);
        assert_eq!(gated.len(), 1, "non incomplete-todo continuations are kept");

        crate::todo::save_todos(&app.session.id, &[done]).expect("save");
        let mut open_case = vec![poke];
        let mut todo = crate::todo::load_todos(&app.session.id).unwrap();
        todo[0].status = "in_progress".to_string();
        crate::todo::save_todos(&app.session.id, &todo).expect("save");
        super::commands::drop_stale_incomplete_todo_pokes(&app, &mut open_case);
        assert_eq!(open_case.len(), 1, "poke is kept while todos are open");
    });
}

#[path = "prompt_history_peer_owner.rs"]
mod prompt_history_peer_owner;
