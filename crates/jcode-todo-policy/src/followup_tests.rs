use super::*;
use crate::{
    ConfidenceState, DeliveryState, GateObservationKind, IntentUnderstanding, is_auto_poke_message,
};

fn todo(content: &str, status: &str) -> TodoItem {
    TodoItem {
        content: content.into(),
        status: status.into(),
        priority: "high".into(),
        id: content.into(),
        ..Default::default()
    }
}

fn done(content: &str, confidence: ConfidenceState) -> TodoItem {
    TodoItem {
        completion_confidence: Some(confidence),
        ..todo(content, "completed")
    }
}

fn snapshot(todos: Vec<TodoItem>) -> TodoSnapshot {
    TodoSnapshot {
        todos,
        ..Default::default()
    }
}

fn kind(decision: &Decision) -> Option<FollowUpKind> {
    decision.follow_up.as_ref().map(|f| f.kind)
}

fn suggestion(name: &str) -> crate::FutureDirection {
    crate::FutureDirection {
        name: name.into(),
        relevance: crate::IntentRelevance::Related,
        promoted_in: None,
    }
}

#[test]
fn related_directions_offer_only_new_work_once_before_final_handoff() {
    let mut s = snapshot(vec![todo("Build", "done"), todo("Discard", "cancelled")]);
    s.plan.future_work = vec![
        suggestion("build"),
        suggestion("  Discard "),
        suggestion("Verify readback"),
        suggestion("VERIFY  readback"),
        crate::FutureDirection {
            relevance: crate::IntentRelevance::Optional,
            ..suggestion("Polish charts")
        },
        crate::FutureDirection {
            promoted_in: Some(1),
            ..suggestion("Already added")
        },
    ];
    assert!(FollowUpPolicy::new(false).decide(&s).follow_up.is_none());
    let mut legacy = serde_json::to_value(FollowUpPolicy::new(true)).unwrap();
    legacy.as_object_mut().unwrap().remove("related_review");
    let mut policy: FollowUpPolicy = serde_json::from_value(legacy).unwrap();
    let review = policy.decide_after_turn(&s, true).follow_up.unwrap();
    assert_eq!(review.kind, FollowUpKind::RelatedDirections);
    assert!(is_auto_poke_message(&review.message));
    assert_eq!(
        crate::auto_poke_display_summary(&review.message),
        Some(review.notice.as_str())
    );
    let body = crate::unwrap_auto_poke_reminder(&review.message);
    assert!(body.contains("todo tool's add"));
    assert_eq!(
        body.lines().skip(1).collect::<Vec<_>>(),
        ["- [related] \"Verify readback\""]
    );
    let mut restored: FollowUpPolicy = serde_json::from_value(serde_json::json!(policy)).unwrap();
    s.plan.future_work.reverse();
    s.plan.title = Some("Updated title".into());
    assert_eq!(
        kind(&restored.decide(&s)),
        Some(FollowUpKind::FinalResponse)
    );
    assert!(restored.decide(&s).follow_up.is_none());
    s.plan.future_work.push(suggestion("Check target"));
    let next = restored.decide(&s).follow_up.unwrap();
    assert!(next.message.contains("Check target") && !next.message.contains("Verify readback"));
    assert!(restored.decide_after_turn(&s, true).follow_up.is_none());
}

#[test]
fn related_directions_deliver_each_name_once_across_batches_and_reload() {
    let mut state = snapshot(vec![todo("Ship", "completed")]);
    state.plan.future_work = (0..=crate::GATE_NAMED_TODO_LIMIT)
        .map(|i| suggestion(&format!("Check {i}")))
        .collect();
    let mut policy = FollowUpPolicy::new(true);
    let first = policy.decide_after_turn(&state, true).follow_up.unwrap();
    assert_eq!(first.kind, FollowUpKind::RelatedDirections);
    assert_eq!(
        first.message.matches("- [related]").count(),
        crate::GATE_NAMED_TODO_LIMIT
    );
    let last = &state.plan.future_work.last().unwrap().name;
    assert!(!first.message.contains(last));
    let mut restored: FollowUpPolicy = serde_json::from_value(serde_json::json!(policy)).unwrap();
    let next = restored.decide_after_turn(&state, true).follow_up.unwrap();
    assert_eq!(next.kind, FollowUpKind::RelatedDirections);
    assert_eq!(next.message.matches("- [related]").count(), 1);
    assert!(next.message.contains(last));
    assert!(restored.decide_after_turn(&state, true).follow_up.is_none());
}

#[test]
fn original_related_review_remains_a_synthetic_reminder() {
    let old = crate::wrap_auto_poke_reminder(
        "Review these related directions against the original user request. Use the todo tool's add field for unfinished, authorized actions that directly advance it. Keep their names and continue the work. Skip duplicates, optional extras and new scope.\n- [related] \"Check readback\"",
    );
    assert_eq!(
        crate::auto_poke_display_summary(&old),
        Some(crate::directions::REVIEW_NOTICE)
    );
}

#[test]
fn related_directions_wait_for_open_work_and_do_not_override_stops() {
    let mut s = snapshot(vec![todo("Finish", "pending")]);
    s.plan.future_work.push(suggestion("Follow up"));
    let mut policy = FollowUpPolicy::new(true);
    assert_eq!(
        kind(&policy.decide(&s)),
        Some(FollowUpKind::IncompleteTodos)
    );
    s.todos[0].status = "completed".into();
    s.goals.push(TodoGoal {
        delivery_state: Some(DeliveryState::Undelivered),
        ..Default::default()
    });
    assert_eq!(kind(&policy.decide(&s)), Some(FollowUpKind::Ownership));
    assert!(policy.decide(&s).follow_up.is_none());
    s.goals[0].cannot_complete = Some("No target available".into());
    assert!(policy.decide_after_turn(&s, true).follow_up.is_none());
    s.goals.clear();
    assert_eq!(
        kind(&policy.decide(&s)),
        Some(FollowUpKind::RelatedDirections)
    );
}

#[test]
fn related_directions_bound_rewordings_and_reset_for_replacement_plan() {
    use crate::directions::MAX_EXPANSIONS;
    let mut policy = FollowUpPolicy::new(true);
    let mut s = snapshot(vec![todo("First", "completed")]);
    for n in 0..MAX_EXPANSIONS {
        s.plan.future_work.push(suggestion(&format!("Check {n}")));
        assert_eq!(
            kind(&policy.decide_after_turn(&s, true)),
            Some(FollowUpKind::RelatedDirections)
        );
    }
    s.plan.future_work.push(suggestion("Another check"));
    assert!(policy.decide_after_turn(&s, true).follow_up.is_none());
    s.todos = vec![todo("Replacement", "completed")];
    s.plan.future_work = vec![suggestion("Check 0")];
    assert_eq!(
        kind(&policy.decide(&s)),
        Some(FollowUpKind::RelatedDirections)
    );
    s.plan.future_work[0].promoted_in = Some(MAX_EXPANSIONS);
    s.plan.future_work.push(suggestion("After limit"));
    assert!(
        FollowUpPolicy::new(true)
            .decide_after_turn(&s, true)
            .follow_up
            .is_none()
    );
}

fn assert_skipped(decision: Decision, reason: &str) {
    assert!(decision.follow_up.is_none());
    assert!(
        decision.notice.as_deref().unwrap().contains(reason),
        "{decision:?}"
    );
}

#[test]
fn completely_blocked_pauses_retries_but_not_independent_work() {
    let mut blocked = todo("no-way-forward", "pending");
    blocked.requires_user_auth = Some(crate::TodoUserAuth {
        reason: "Required data is permanently unavailable".into(),
    });
    assert!(todo_requires_user_auth(&blocked));
    let mut state = snapshot(vec![blocked]);
    state.long_session_review_due = true;
    let mut policy = FollowUpPolicy::new(true);
    for _ in 0..10 {
        assert_skipped(policy.decide(&state), "permanently unavailable");
    }
    state.long_session_review_due = false;
    state.todos.push(todo("independent", "pending"));
    let followup = policy.decide(&state).follow_up.unwrap();
    assert!(followup.message.contains("independent"));
    assert!(!followup.message.contains("no-way-forward"));
    state.todos.pop();
    state.todos[0].requires_user_auth = None;
    assert_eq!(
        kind(&policy.decide(&state)),
        Some(FollowUpKind::IncompleteTodos)
    );
    for status in ["completed", "cancelled", "done"] {
        state.todos[0].status = status.into();
        state.todos[0].requires_user_auth = Some(crate::TodoUserAuth::default());
        assert!(!todo_requires_user_auth(&state.todos[0]));
    }
}

#[test]
fn user_auth_ignores_invalid_programmatic_snapshots() {
    for reason in ["", " \n\t"] {
        let mut item = todo("still actionable", "pending");
        item.requires_user_auth = Some(crate::TodoUserAuth {
            reason: reason.into(),
        });
        assert!(!todo_requires_user_auth(&item));
        let mut policy = FollowUpPolicy::new(true);
        let decision = policy.decide(&snapshot(vec![item]));
        assert_eq!(kind(&decision), Some(FollowUpKind::IncompleteTodos));
    }
    let mut valid = todo("owner approval", "pending");
    valid.requires_user_auth = Some(crate::TodoUserAuth {
        reason: " Required data is permanently unavailable ".into(),
    });
    assert!(todo_requires_user_auth(&valid));
    valid.status = "completed".into();
    assert!(!todo_requires_user_auth(&valid));
}

#[test]
fn removed_user_action_condition_does_not_pause_work() {
    let item: TodoItem = serde_json::from_value(serde_json::json!({
        "id": "old", "content": "Continue work", "status": "pending", "priority": "high",
        "requires_user_action": {"action": "Choose an option", "reason": "Preference"}
    }))
    .unwrap();
    assert!(item.requires_user_auth.is_none());
    let mut policy = FollowUpPolicy::new(true);
    assert_eq!(
        kind(&policy.decide(&snapshot(vec![item]))),
        Some(FollowUpKind::IncompleteTodos)
    );
}

#[test]
fn user_auth_serialization_rejects_missing_or_blank_fields() {
    let legacy =
        serde_json::json!({"id":"a", "content":"A", "status":"pending", "priority":"high"});
    assert!(
        serde_json::from_value::<TodoItem>(legacy.clone())
            .unwrap()
            .requires_user_auth
            .is_none()
    );
    for required in [
        serde_json::json!({"reason":""}),
        serde_json::json!({"reason":" \n\t"}),
        serde_json::json!({}),
    ] {
        let mut value = legacy.clone();
        value["requires_user_auth"] = required;
        assert!(serde_json::from_value::<TodoItem>(value).is_err());
    }
    let mut value = legacy;
    value["requires_user_auth"] = serde_json::json!({"reason":"No implementation exists"});
    let item: TodoItem = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(item).unwrap()["requires_user_auth"],
        value["requires_user_auth"]
    );
}

#[test]
fn goal_that_cannot_complete_stops_only_its_own_todos_without_spending_budget() {
    let mut abandoned = todo("migrate data", "pending");
    abandoned.group = Some("migration".into());
    let mut state = snapshot(vec![abandoned.clone()]);
    state.goals = vec![TodoGoal {
        group: Some(" migration ".into()),
        cannot_complete: Some("Source data was deleted upstream".into()),
        ..Default::default()
    }];
    state.long_session_review_due = true;
    let mut policy = FollowUpPolicy::new(true);
    for _ in 0..10 {
        assert_skipped(policy.decide(&state), "deleted upstream");
    }
    assert!(is_incomplete_todo(&abandoned));
    assert!(todo_goal_cannot_complete(&abandoned, &state.goals));
    assert_eq!(
        todo_cannot_complete_reason(&abandoned, &state.goals),
        Some("Source data was deleted upstream")
    );
    state.long_session_review_due = false;
    // Ungrouped work belongs to a different goal and stays actionable.
    state.todos.push(todo("independent", "pending"));
    assert!(!todo_goal_cannot_complete(&state.todos[1], &state.goals));
    let followup = policy.decide(&state).follow_up.unwrap();
    assert!(followup.message.contains("independent"));
    assert!(!followup.message.contains("migrate data"));
    state.todos.pop();
    // A blank reason is not a declaration, and clearing it resumes the work.
    for cleared in [Some(" \n".to_string()), None] {
        state.goals[0].cannot_complete = cleared;
        assert!(!todo_goal_cannot_complete(&state.todos[0], &state.goals));
    }
    let followup = policy.decide(&state).follow_up.unwrap();
    assert_eq!(followup.kind, FollowUpKind::IncompleteTodos);
    assert!(followup.message.contains("migrate data"));
    assert_eq!(state.todos[0].status, "pending");
}

#[test]
fn removed_item_blockers_never_pause_work() {
    // Old sessions stored item-level blockers. They load as ordinary
    // actionable todos instead of failing or staying silently suppressed.
    let loaded: TodoItem = serde_json::from_value(serde_json::json!({
        "id":"a", "content":"A", "status":"pending", "priority":"high",
        "external_blocker": {"reason":"wait", "review_at":"2099-01-01T00:00:00Z"},
        "completely_blocked": {"reason":"No way forward"}
    }))
    .unwrap();
    assert!(loaded.requires_user_auth.is_none());
    let mut policy = FollowUpPolicy::new(true);
    assert_eq!(
        kind(&policy.decide(&snapshot(vec![loaded]))),
        Some(FollowUpKind::IncompleteTodos)
    );
}

#[test]
fn running_dependencies_pause_without_consuming_reviews() {
    let mut policy = FollowUpPolicy::new(true);
    let mut state = snapshot(vec![TodoItem {
        requires_user_auth: None,
        waiting_reason: None,
        waiting_on: vec!["build".into()],
        ..todo("validate", "in_progress")
    }]);
    for _ in 0..12 {
        assert_eq!(
            kind(&policy.decide(&state)),
            Some(FollowUpKind::IncompleteTodos)
        );
    }
    state.running_background_tasks = vec!["build".into()];
    state.long_session_review_due = true;
    for _ in 0..10 {
        assert_skipped(policy.decide(&state), "running task build");
    }
    state.running_background_tasks.clear();
    state.long_session_review_due = false;
    for _ in 0..12 {
        assert_eq!(
            kind(&policy.decide(&state)),
            Some(FollowUpKind::IncompleteTodos)
        );
    }
}

#[test]
fn mixed_dependencies_poke_only_actionable_todos() {
    let mut policy = FollowUpPolicy::new(true);
    let mut state = snapshot(vec![
        TodoItem {
            requires_user_auth: None,
            waiting_reason: None,
            waiting_on: vec!["build".into()],
            ..todo("blocked-validation", "pending")
        },
        todo("write-tests", "in_progress"),
    ]);
    state.running_background_tasks = vec!["build".into()];
    let decision = policy.decide(&state);
    let follow_up = decision
        .follow_up
        .expect("independent work should continue");
    assert_eq!(follow_up.kind, FollowUpKind::IncompleteTodos);
    assert!(
        crate::unwrap_auto_poke_reminder(&follow_up.message)
            .starts_with("You have 1 incomplete todo.")
    );
    assert!(follow_up.message.contains("write-tests"));
    assert!(!follow_up.message.contains("blocked-validation"));
    assert!(is_auto_poke_message(&follow_up.message));
}

#[test]
fn dependencies_only_block_when_runtime_confirms_running() {
    let todo = TodoItem {
        requires_user_auth: None,
        waiting_reason: None,
        waiting_on: vec!["first".into(), "second".into()],
        ..todo("work", "pending")
    };
    assert!(!todo_waits_on_running_task(&todo, |_| false));
    assert!(todo_waits_on_running_task(&todo, |id| id == "second"));
    assert!(!todo_waits_on_running_task(&todo, |id| id == "unrelated"));
    let mut policy = FollowUpPolicy::new(true);
    assert_eq!(
        kind(&policy.decide(&snapshot(vec![todo]))),
        Some(FollowUpKind::IncompleteTodos)
    );
}

#[test]
fn disabled_policy_never_follows_up() {
    let mut policy = FollowUpPolicy::new(false);
    assert_skipped(
        policy.decide(&snapshot(vec![todo("a", "pending")])),
        "auto-poke is off",
    );
    policy.enable();
    assert_eq!(
        kind(&policy.decide(&snapshot(vec![todo("a", "pending")]))),
        Some(FollowUpKind::IncompleteTodos)
    );
}

#[test]
fn unchanged_todos_keep_poking_until_disabled() {
    let mut policy = FollowUpPolicy::new(true);
    let open = snapshot(vec![todo("a", "pending"), todo("b", "in_progress")]);
    let first = policy.decide(&open);
    let follow_up = first.follow_up.expect("poke");
    assert_eq!(follow_up.kind, FollowUpKind::IncompleteTodos);
    assert!(is_auto_poke_message(&follow_up.message));
    assert!(follow_up.notice.contains("2 incomplete todos"));
    assert!(follow_up.notice.contains("/poke off"));
    assert!(!follow_up.notice.contains("left"));
    for _ in 0..300 {
        assert_eq!(
            kind(&policy.decide(&open)),
            Some(FollowUpKind::IncompleteTodos)
        );
    }
    policy.reset_cycle();
    assert_eq!(
        kind(&policy.decide(&open)),
        Some(FollowUpKind::IncompleteTodos)
    );
    policy.disable();
    policy.reset_cycle();
    assert_skipped(policy.decide(&open), "auto-poke is off");
    let changed = snapshot(vec![todo("changed", "pending")]);
    assert_skipped(policy.decide(&changed), "auto-poke is off");
}

#[test]
fn no_todos_stays_armed_and_quiet() {
    let mut policy = FollowUpPolicy::new(true);
    assert_eq!(policy.decide(&TodoSnapshot::default()), Decision::default());
    assert!(policy.is_enabled());
    assert_eq!(
        kind(&policy.decide(&snapshot(vec![todo("a", "pending")]))),
        Some(FollowUpKind::IncompleteTodos)
    );
}

#[test]
fn completed_work_skips_digest_and_runs_validation_then_final_response_once() {
    let mut policy = FollowUpPolicy::new(true);
    policy.set_gate_digest_enabled(true);
    policy.gate_digest_delivered = true;
    let mut state = TodoSnapshot {
        todos: vec![done("ship", ConfidenceState::Plausible)],
        plan: TodoPlan {
            understands_user_intent: Some(IntentUnderstanding::Clear),
            ..Default::default()
        },
        gate_observations: vec![GateObservation {
            kind: GateObservationKind::IntentUnderstanding,
            group: None,
            state: Some("partial".into()),
        }],
        ..Default::default()
    };

    let validation = policy.decide(&state);
    assert!(validation.effects.clear_gate_observations);
    state.gate_observations.clear();
    assert_eq!(kind(&validation), Some(FollowUpKind::CompletionValidation));
    assert!(validation.follow_up.unwrap().message.contains("\"ship\""));

    state.todos = vec![done("ship", ConfidenceState::Verified)];
    let final_response = policy.decide(&state);
    assert_eq!(kind(&final_response), Some(FollowUpKind::FinalResponse));
    assert!(final_response.follow_up.unwrap().notice.is_empty());
    // The final-response turn itself must not trigger another cycle.
    assert_eq!(policy.decide(&state), Decision::default());
    // New work starts a fresh cycle.
    state.todos.push(todo("follow-up", "pending"));
    assert_eq!(
        kind(&policy.decide(&state)),
        Some(FollowUpKind::IncompleteTodos)
    );
}

#[test]
fn default_policy_skips_all_quality_reviews_but_keeps_open_work_pokes() {
    let mut spiked = done("ship", ConfidenceState::Verified);
    spiked.confidence_history = vec![ConfidenceState::Speculative, ConfidenceState::Verified];
    for item in [spiked, done("ship", ConfidenceState::Speculative)] {
        let state = TodoSnapshot {
            todos: vec![item],
            goals: vec![TodoGoal {
                delivery_state: Some(DeliveryState::Delivered),
                ..Default::default()
            }],
            long_session_review_due: true,
            ..Default::default()
        };
        let mut policy = FollowUpPolicy::new(true);
        assert_eq!(policy.decide_after_turn(&state, true), Decision::default());
        assert_eq!(policy.decide(&state), Decision::default());
        let open = TodoSnapshot {
            todos: vec![todo("continue", "pending")],
            long_session_review_due: true,
            ..Default::default()
        };
        assert_eq!(
            kind(&policy.decide(&open)),
            Some(FollowUpKind::IncompleteTodos)
        );
    }
}

#[test]
fn default_delivery_poke_tracks_outcome_even_after_final_answer_or_without_items() {
    for todos in [vec![], vec![done("attempt", ConfidenceState::Verified)]] {
        let mut policy = FollowUpPolicy::new(true);
        let mut s = snapshot(todos);
        s.goals.push(TodoGoal {
            verification_state: Some(crate::VerificationState::CheckedEndToEnd),
            ..Default::default()
        });
        for state in [
            DeliveryState::Undelivered,
            DeliveryState::PartiallyDelivered,
        ] {
            s.goals[0].delivery_state = Some(state);
            let poke = policy.decide_after_turn(&s, true).follow_up.unwrap();
            assert_eq!(poke.kind, FollowUpKind::Ownership);
            assert!(poke.message.contains("still undelivered"));
            assert!(
                policy.decide(&s).follow_up.is_none(),
                "unchanged gap must not loop"
            );
        }
        s.goals[0].delivery_state = Some(DeliveryState::Delivered);
        assert!(policy.decide_after_turn(&s, true).follow_up.is_none());
    }
}

#[test]
fn default_delivery_poke_respects_stops_cancellation_and_opt_out() {
    let goal = TodoGoal {
        delivery_state: Some(DeliveryState::PartiallyDelivered),
        ..Default::default()
    };
    let mut s = snapshot(vec![todo("withdrawn", "cancelled")]);
    s.goals.push(goal.clone());
    assert!(
        FollowUpPolicy::new(true)
            .decide_after_turn(&s, true)
            .follow_up
            .is_none()
    );
    s.todos.clear();
    assert!(FollowUpPolicy::new(false).decide(&s).follow_up.is_none());
    s.goals[0].cannot_complete = Some("source no longer exists".into());
    assert!(FollowUpPolicy::new(true).decide(&s).follow_up.is_none());
    s.goals[0] = TodoGoal {
        iteration_maturity: Some(crate::IterationMaturity::PlateauConfirmed),
        stopping_evidence: Some("one approach plateaued; next approach remains".into()),
        ..goal.clone()
    };
    assert_eq!(
        kind(&FollowUpPolicy::new(true).decide(&s)),
        Some(FollowUpKind::Ownership)
    );
    s.goals[0] = TodoGoal {
        iteration_maturity: Some(crate::IterationMaturity::BudgetExhausted),
        stopping_evidence: Some("user's time limit reached".into()),
        ..goal
    };
    assert_eq!(
        kind(&FollowUpPolicy::new(true).decide(&s)),
        Some(FollowUpKind::Ownership)
    );
    s.goals[0].stopping_evidence = None;
    assert_eq!(
        kind(&FollowUpPolicy::new(true).decide(&s)),
        Some(FollowUpKind::Ownership)
    );
}

#[test]
fn delivery_poke_continues_after_new_completed_todos_even_when_still_partially_delivered() {
    let mut policy = FollowUpPolicy::new(true);
    let mut s = snapshot(vec![done("phase 1", ConfidenceState::Verified)]);
    s.todos[0].group = Some("graph integration".into());
    s.goals.push(TodoGoal {
        group: Some("graph integration".into()),
        delivery_state: Some(DeliveryState::PartiallyDelivered),
        verification_state: Some(crate::VerificationState::CheckedEndToEnd),
        ..Default::default()
    });

    // Each turn adds and completes new todo work while the goal honestly stays
    // partially_delivered. This is forward progress, not a stall, even beyond
    // MAX_GATE_ATTEMPTS milestones.
    for step in 2..=(MAX_GATE_ATTEMPTS + 3) {
        let poke = policy.decide_after_turn(&s, true).follow_up.unwrap();
        assert_eq!(poke.kind, FollowUpKind::Ownership);
        assert!(poke.message.contains("partially_delivered"));

        // Repeating or merely reordering the same completed todos must stop.
        assert!(policy.decide_after_turn(&s, true).follow_up.is_none());
        let mut reordered = s.clone();
        reordered.todos.reverse();
        assert!(
            policy
                .decide_after_turn(&reordered, true)
                .follow_up
                .is_none()
        );

        let mut next = done(&format!("phase {step}"), ConfidenceState::Verified);
        next.group = Some("graph integration".into());
        s.todos.push(next);
    }

    // Final milestone still pokes after new completed todo work.
    assert_eq!(
        kind(&policy.decide_after_turn(&s, true)),
        Some(FollowUpKind::Ownership)
    );
}

#[test]
fn delivered_goal_only_cycles_do_not_consume_future_retry_budgets() {
    let mut policy = FollowUpPolicy::new(true);
    let mut s = snapshot(vec![]);
    s.goals.push(TodoGoal::default());
    for _ in 0..=MAX_GATE_ATTEMPTS {
        s.goals[0].delivery_state = Some(DeliveryState::Undelivered);
        assert_eq!(kind(&policy.decide(&s)), Some(FollowUpKind::Ownership));
        s.goals[0].delivery_state = Some(DeliveryState::Delivered);
        assert!(policy.decide(&s).follow_up.is_none());
    }
}

#[test]
fn delivery_poke_targets_independent_goal_while_a_worker_is_running() {
    let mut active = todo("waiting", "in_progress");
    active.group = Some("worker goal".into());
    active.assigned_to = Some("worker".into());
    let mut s = snapshot(vec![active]);
    s.running_workers.push("worker".into());
    for label in ["worker goal", "parent goal"] {
        s.goals.push(TodoGoal {
            group: Some(label.into()),
            delivery_state: Some(DeliveryState::PartiallyDelivered),
            ..Default::default()
        });
    }
    let poke = FollowUpPolicy::new(true).decide(&s).follow_up.unwrap();
    assert_eq!(poke.kind, FollowUpKind::Ownership);
    assert!(poke.message.contains("parent goal"));
    assert!(!poke.message.contains("worker goal"));
}

#[test]
fn weak_points_do_not_delay_completed_work() {
    let mut policy = FollowUpPolicy::new(true);
    let state = TodoSnapshot {
        todos: vec![done("ship", ConfidenceState::Verified)],
        gate_observations: [
            GateObservationKind::IntentUnderstanding,
            GateObservationKind::ClosedFeedbackLoop,
            GateObservationKind::FeedbackLoopRelevance,
            GateObservationKind::FeedbackLoopCoverage,
            GateObservationKind::FeedbackLoopTraceability,
        ]
        .into_iter()
        .map(|kind| GateObservation {
            kind,
            group: None,
            state: None,
        })
        .collect(),
        ..Default::default()
    };
    let decision = policy.decide(&state);
    assert_eq!(kind(&decision), Some(FollowUpKind::FinalResponse));
    assert!(decision.effects.clear_gate_observations);
    // Even an unacknowledged observation log cannot restart the cycle.
    assert_eq!(policy.decide(&state), Decision::default());
}

#[test]
fn empty_digest_still_consumes_the_log() {
    let mut policy = FollowUpPolicy::new(true);
    let state = TodoSnapshot {
        todos: vec![done("ship", ConfidenceState::Verified)],
        gate_observations: Vec::new(),
        ..Default::default()
    };
    // No observations: nothing to clear.
    assert!(!policy.decide(&state).effects.clear_gate_observations);
}

#[test]
fn opted_in_digest_runs_once_and_preserves_validation() {
    let mut policy = FollowUpPolicy::new(true);
    policy.set_gate_digest_enabled(true);
    let state = TodoSnapshot {
        todos: vec![done("ship", ConfidenceState::Plausible)],
        gate_observations: vec![GateObservation {
            kind: GateObservationKind::IntentUnderstanding,
            group: None,
            state: Some("partial".into()),
        }],
        ..Default::default()
    };
    let digest = policy.decide(&state);
    assert_eq!(kind(&digest), Some(FollowUpKind::GateDigest));
    assert!(digest.effects.clear_gate_observations);
    assert!(
        digest
            .follow_up
            .unwrap()
            .message
            .starts_with(crate::TODO_GATE_DIGEST_PREFIX)
    );
    // Even an unacknowledged/repeated log must not cause another digest.
    assert_eq!(
        kind(&policy.decide(&state)),
        Some(FollowUpKind::CompletionValidation)
    );
    assert_eq!(
        kind(&policy.decide(&snapshot(vec![todo("new", "pending")]))),
        Some(FollowUpKind::IncompleteTodos)
    );
    assert_eq!(kind(&policy.decide(&state)), Some(FollowUpKind::GateDigest));
    assert_eq!(policy.decide(&TodoSnapshot::default()), Decision::default());
    assert_eq!(kind(&policy.decide(&state)), Some(FollowUpKind::GateDigest));
    policy.reset_cycle();
    assert_eq!(kind(&policy.decide(&state)), Some(FollowUpKind::GateDigest));
    policy.disable();
    assert_eq!(policy.decide(&state), Decision::default());
    policy.enable();
    assert_eq!(kind(&policy.decide(&state)), Some(FollowUpKind::GateDigest));
    policy.set_gate_digest_enabled(false);
    policy.reset_cycle();
    assert_eq!(
        kind(&policy.decide(&state)),
        Some(FollowUpKind::FinalResponse)
    );
}

#[test]
fn ownership_gate_asks_once_per_distinct_gap() {
    let mut policy = FollowUpPolicy::new(true);
    policy.set_gate_digest_enabled(true);
    let state = TodoSnapshot {
        todos: vec![done("ship", ConfidenceState::Verified)],
        goals: vec![TodoGoal {
            delivery_state: Some(DeliveryState::Undelivered),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert_eq!(kind(&policy.decide(&state)), Some(FollowUpKind::Ownership));
    // Same assessment: stop instead of looping or claiming success.
    assert_eq!(policy.decide(&state), Decision::default());
}

#[test]
fn confidence_spike_is_challenged_once() {
    let mut policy = FollowUpPolicy::new(true);
    policy.set_gate_digest_enabled(true);
    let mut spiked = done("ship", ConfidenceState::Verified);
    spiked.confidence_history = vec![ConfidenceState::Speculative, ConfidenceState::Verified];
    let state = snapshot(vec![spiked]);
    assert_eq!(
        kind(&policy.decide(&state)),
        Some(FollowUpKind::ConfidenceSpike)
    );
    assert_eq!(
        kind(&policy.decide(&state)),
        Some(FollowUpKind::FinalResponse)
    );
}

#[test]
fn long_session_review_precedes_poke_and_is_marked() {
    let mut policy = FollowUpPolicy::new(true);
    policy.set_gate_digest_enabled(true);
    let state = TodoSnapshot {
        todos: vec![todo("a", "in_progress")],
        long_session_review_due: true,
        ..Default::default()
    };
    let decision = policy.decide(&state);
    assert_eq!(kind(&decision), Some(FollowUpKind::LongSessionReview));
    assert!(decision.effects.mark_long_session_review_delivered);
}

#[test]
fn exhausted_gate_budget_disarms_with_notice_and_rearms_for_new_work() {
    let mut policy = FollowUpPolicy::new(true);
    policy.set_gate_digest_enabled(true);
    let mut sent = 0;
    let mut stopped = false;
    for round in 0..(MAX_GATE_ATTEMPTS as usize + 3) {
        // Keep changing wording so ownership de-dup does not stop it first,
        // while validation never passes.
        let state = snapshot(vec![done(
            &format!("ship {round}"),
            ConfidenceState::Speculative,
        )]);
        let decision = policy.decide(&state);
        if decision.follow_up.is_some() {
            sent += 1;
        }
        if decision.notice.is_some() {
            stopped = true;
            break;
        }
    }
    assert!(stopped, "breaker must trip");
    assert_eq!(sent, MAX_GATE_ATTEMPTS as usize);
    assert_eq!(
        policy.decide(&snapshot(vec![done(
            "ship x",
            ConfidenceState::Speculative
        )])),
        Decision::default()
    );
    assert_eq!(
        kind(&policy.decide(&snapshot(vec![todo("new", "pending")]))),
        Some(FollowUpKind::IncompleteTodos)
    );
}

#[test]
fn disable_sticks_until_enabled() {
    let mut policy = FollowUpPolicy::new(true);
    policy.disable();
    assert!(!policy.is_enabled());
    assert_skipped(
        policy.decide(&snapshot(vec![todo("a", "pending")])),
        "auto-poke is off",
    );
}

#[test]
fn snapshot_round_trips_through_json() {
    let state = TodoSnapshot {
        todos: vec![todo("a", "pending")],
        long_session_review_due: true,
        ..Default::default()
    };
    let json = serde_json::to_string(&state).unwrap();
    assert_eq!(serde_json::from_str::<TodoSnapshot>(&json).unwrap(), state);
    assert_eq!(
        serde_json::from_str::<TodoSnapshot>("{}").unwrap(),
        TodoSnapshot::default()
    );
}

#[test]
fn delivered_final_latches_completion_without_requesting_another_response() {
    let mut policy = FollowUpPolicy::new(true);
    let mut state = snapshot(vec![done("ship", ConfidenceState::Verified)]);
    state.gate_observations.push(GateObservation {
        kind: GateObservationKind::IntentUnderstanding,
        group: None,
        state: Some("partial".into()),
    });
    let decision = policy.decide_after_turn(&state, true);
    assert_eq!(decision.follow_up, None);
    assert!(decision.notice.is_none());
    assert!(decision.effects.clear_gate_observations);
    assert!(policy.final_response_requested);
    assert_eq!(
        policy.final_response_fingerprint,
        Some((state.todos.clone(), state.plan.clone(), state.goals.clone()))
    );
    // A later turn without a response or with stale observations stays quiet.
    assert_eq!(policy.decide_after_turn(&state, false), Decision::default());
    assert_eq!(policy.decide_after_turn(&state, true), Decision::default());
    assert_eq!(policy.decide(&state), Decision::default());

    // Changed completed todos start a fresh cycle and can request a response.
    state
        .todos
        .push(done("follow-up", ConfidenceState::Verified));
    assert_eq!(
        kind(&policy.decide_after_turn(&state, false)),
        Some(FollowUpKind::FinalResponse)
    );
    state.todos.push(todo("new work", "pending"));
    assert_eq!(
        kind(&policy.decide_after_turn(&state, true)),
        Some(FollowUpKind::IncompleteTodos)
    );
}

#[test]
fn absent_final_response_preserves_legacy_decision() {
    let state = snapshot(vec![done("ship", ConfidenceState::Verified)]);
    let mut legacy = FollowUpPolicy::new(true);
    let mut explicit = FollowUpPolicy::new(true);
    let decision = explicit.decide_after_turn(&state, false);
    assert_eq!(kind(&decision), Some(FollowUpKind::FinalResponse));
    assert_eq!(decision, legacy.decide(&state));
    assert_eq!(explicit, legacy);
}

#[test]
fn delivered_final_does_not_bypass_work_or_quality_gates() {
    let mut review = snapshot(vec![todo("work", "pending")]);
    review.long_session_review_due = true;
    let mut ownership = snapshot(vec![done("ship", ConfidenceState::Verified)]);
    ownership.goals.push(TodoGoal {
        delivery_state: Some(DeliveryState::Undelivered),
        ..Default::default()
    });
    let mut spike = done("ship", ConfidenceState::Verified);
    spike.confidence_history = vec![ConfidenceState::Speculative, ConfidenceState::Verified];
    let mut digest = snapshot(vec![done("ship", ConfidenceState::Verified)]);
    digest.gate_observations.push(GateObservation {
        kind: GateObservationKind::IntentUnderstanding,
        group: None,
        state: Some("partial".into()),
    });
    for (state, expected) in [
        (review, FollowUpKind::LongSessionReview),
        (
            snapshot(vec![todo("work", "pending")]),
            FollowUpKind::IncompleteTodos,
        ),
        (ownership, FollowUpKind::Ownership),
        (
            snapshot(vec![done("ship", ConfidenceState::Plausible)]),
            FollowUpKind::CompletionValidation,
        ),
        (snapshot(vec![spike]), FollowUpKind::ConfidenceSpike),
        (digest, FollowUpKind::GateDigest),
    ] {
        let mut legacy = FollowUpPolicy::new(true);
        legacy.set_gate_digest_enabled(true);
        let mut delivered = legacy.clone();
        let decision = delivered.decide_after_turn(&state, true);
        assert_eq!(kind(&decision), Some(expected));
        assert_eq!(decision, legacy.decide(&state));
        assert_eq!(delivered, legacy);
        assert!(!delivered.final_response_requested);
        assert!(delivered.final_response_fingerprint.is_none());
    }
}

#[test]
fn delivered_final_preserves_gate_breaker_and_disabled_policy() {
    let state = snapshot(vec![done("ship", ConfidenceState::Speculative)]);
    let mut policy = FollowUpPolicy::new(true);
    policy.set_gate_digest_enabled(true);
    for _ in 0..MAX_GATE_ATTEMPTS {
        assert_eq!(
            kind(&policy.decide_after_turn(&state, true)),
            Some(FollowUpKind::CompletionValidation)
        );
    }
    let stopped = policy.decide_after_turn(&state, true);
    assert!(stopped.notice.is_some());
    assert!(stopped.follow_up.is_none());
    assert!(!policy.final_response_requested);
    assert!(policy.final_response_fingerprint.is_none());
    policy.disable();
    assert_eq!(policy.decide_after_turn(&state, true), Decision::default());
}

/// Field report: "Validate further: <todo>" kept firing every few seconds for
/// a todo whose goal was already marked `constraints_exhausted` with stopping
/// evidence. More turns cannot lift an exhausted constraint.
#[test]
fn documented_stop_exempts_its_todos_from_validation_nudges() {
    let mut blocked = done("ship", ConfidenceState::Plausible);
    blocked.group = Some("release".into());
    let mut other = done("docs", ConfidenceState::Plausible);
    other.group = Some("docs".into());
    let stop = |evidence: Option<&str>| crate::TodoGoal {
        group: Some("release".into()),
        iteration_maturity: Some(crate::IterationMaturity::ConstraintsExhausted),
        stopping_evidence: evidence.map(str::to_string),
        ..Default::default()
    };

    let mut policy = FollowUpPolicy::new(true);
    policy.set_gate_digest_enabled(true);
    let mut state = snapshot(vec![blocked.clone()]);
    state.goals = vec![stop(Some(
        "staging access was revoked; cannot run the smoke test",
    ))];
    for _ in 0..(MAX_GATE_ATTEMPTS as usize + 2) {
        let decision = policy.decide(&state);
        assert_ne!(kind(&decision), Some(FollowUpKind::CompletionValidation));
        assert!(decision.notice.is_none(), "must not trip the stall breaker");
    }

    // Without evidence the stop is unsupported, so a nudge still applies.
    let mut policy = FollowUpPolicy::new(true);
    policy.set_gate_digest_enabled(true);
    state.goals = vec![stop(None)];
    assert!(policy.decide(&state).follow_up.is_some());
    assert_eq!(
        crate::todos_needing_validation(&state.todos, &state.goals).len(),
        1
    );

    // Other groups are still validated, and only they are named.
    let mut policy = FollowUpPolicy::new(true);
    policy.set_gate_digest_enabled(true);
    state.todos = vec![blocked, other];
    state.goals = vec![stop(Some("staging access was revoked"))];
    let followup = policy.decide(&state).follow_up.unwrap();
    assert_eq!(followup.kind, FollowUpKind::CompletionValidation);
    assert!(
        followup.message.contains("\"docs\""),
        "{}",
        followup.message
    );
    assert!(
        !followup.message.contains("\"ship\""),
        "{}",
        followup.message
    );
}

#[test]
fn exhausted_legacy_budget_does_not_suppress_pokes_after_reload() {
    let mut legacy = serde_json::to_value(FollowUpPolicy::new(true)).unwrap();
    legacy["incomplete_budget"] =
        serde_json::json!({"fingerprint":[["a","pending"]],"attempts":10});
    let mut policy: FollowUpPolicy = serde_json::from_value(legacy).unwrap();
    assert_eq!(
        kind(&policy.decide(&snapshot(vec![todo("a", "pending")]))),
        Some(FollowUpKind::IncompleteTodos)
    );
}
