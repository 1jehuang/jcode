use super::*;

#[test]
fn run_delivery_continues_empty_and_completed_snapshots_without_quality_review() {
    let mut completed = test_todo("ship", "completed", "high", None, None);
    completed.group = Some("ship".into());
    for todos in [vec![], vec![completed]] {
        let mut budget = todo_followup::RunDeliveryBudget::default();
        let goals = || vec![run_delivery_goal("ship")];
        let message = crate::todo::undelivered_goal_message(&todos, &goals()).unwrap();
        assert_eq!(
            budget.follow_up(&todos, goals, true),
            Some(Err("turn_limit"))
        );
        assert_eq!(budget.follow_up(&todos, goals, false), Some(Ok(message)));
        assert_eq!(
            budget.follow_up(&todos, goals, false),
            Some(Err("unchanged_delivery"))
        );
        let mut goal = run_delivery_goal("ship");
        goal.delivery_state = Some(crate::todo::DeliveryState::Delivered);
        assert_eq!(budget.follow_up(&todos, || vec![goal], false), None);
    }
}

#[test]
fn run_delivery_defers_to_open_work_and_bounds_changing_messages() {
    let mut budget = todo_followup::RunDeliveryBudget::default();
    let open = dependency_todo("waiting", &["task"]);
    assert_eq!(
        budget.follow_up(&[open], || panic!("open work takes precedence"), false),
        None
    );
    for i in 0..todo_followup::MAX_DELIVERY_ATTEMPTS {
        assert!(matches!(
            budget.follow_up(&[], || vec![run_delivery_goal(&i.to_string())], false),
            Some(Ok(_))
        ));
    }
    assert_eq!(
        budget.follow_up(&[], || vec![run_delivery_goal("new")], false),
        Some(Err("delivery_attempt_limit"))
    );
}

#[test]
fn run_stops_with_a_notice_when_unreadable_files_may_hide_work() {
    use crate::todo::store::{TodoFile, todo_file_path};
    let _guard = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let id = "session_unreadable_todos";
    let reason = || todo_followup::run_stop_notice(false, id).map(|(reason, _)| reason);
    assert_eq!(reason(), None);

    crate::todo::save_todos(id, &[test_todo("ship", "completed", "high", None, None)]).unwrap();
    std::fs::write(todo_file_path(home.path(), id, TodoFile::Goals), "not json").unwrap();
    assert_eq!(reason(), Some("unreadable_todos"));

    // An open todo keeps the run going, whatever the goals say.
    crate::todo::save_todos(id, &[test_todo("ship", "pending", "high", None, None)]).unwrap();
    assert_eq!(reason(), None);

    let session = "session_unreadable_todos_only";
    let todos = todo_file_path(home.path(), session, TodoFile::Todos);
    std::fs::write(todos, "not json").unwrap();
    let (reason, _) = todo_followup::run_stop_notice(false, session).unwrap();
    assert_eq!(reason, "unreadable_todos");
}

#[test]
fn run_auto_poke_default_skips_quality_reviews_but_keeps_unfinished_work() {
    let mut spiked = test_todo(
        "a",
        "completed",
        "high",
        Some(ConfidenceState::Speculative),
        Some(ConfidenceState::Verified),
    );
    spiked.confidence_history = vec![ConfidenceState::Speculative, ConfidenceState::Verified];
    for todo in [spiked, test_todo("b", "completed", "high", None, None)] {
        assert!(
            build_run_auto_poke_follow_up_from_todos(
                false,
                &[todo],
                false,
                Some("stale digest".into())
            )
            .is_none()
        );
    }
    let open = test_todo("open", "pending", "high", None, None);
    assert!(matches!(
        build_run_auto_poke_follow_up_from_todos(false, &[open], false, None),
        Some(RunAutoPokeFollowUp::Incomplete { .. })
    ));
}
