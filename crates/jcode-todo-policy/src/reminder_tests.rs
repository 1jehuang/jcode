use super::*;

#[test]
fn actionable_reminder_continues_authorized_work_without_granting_permission() {
    let todos = [
        ("standalone-capture", "Capture standalone native source CLI"),
        ("standalone-gates", "Validate standalone capture and ship"),
        (
            "complete-input-capture",
            "Complete consistent native input capture",
        ),
    ]
    .map(|(id, content)| TodoItem {
        id: id.into(),
        content: content.into(),
        ..Default::default()
    });
    let message = build_actionable_poke_message(&todos);
    assert!(message.ends_with("\nActionable todos:\n- \"Capture standalone native source CLI\"\n- \"Validate standalone capture and ship\"\n- \"Complete consistent native input capture\"\n</system-reminder>"));
    for poke in [message, build_auto_poke_message(1)] {
        assert!(is_auto_poke_message(&poke));
        assert!(poke.contains("Don't wait for a user reply"));
        assert!(poke.contains("This reminder is not approval"));
        assert!(poke.contains("once and stop"));
    }
}

#[test]
fn actionable_reminder_preserves_exact_public_name_without_internal_id() {
    let name = format!("{} \"quoted\"\nname", "long task ".repeat(12));
    let todo = TodoItem {
        id: "private-internal-id".into(),
        content: name.clone(),
        ..Default::default()
    };
    let message = build_actionable_poke_message(&[todo]);
    assert!(message.ends_with(&format!(
        "\n- {}\n</system-reminder>",
        serde_json::json!(name)
    )));
    assert!(!message.contains("private-internal-id"));
}

#[test]
fn saved_actionable_reminders_remain_synthetic_with_legacy_guidance() {
    let prefix = "You have 1 incomplete todo. Keep working on them.\nActionable todos:\n- capture: \"Capture input\"";
    for suffix in [
        "",
        "\nLeave todos waiting on still-running background tasks alone until their dependencies finish. Leave externally blocked todos alone until their review deadlines or an explicit blocker update. Leave todos marked Absolutely requires user action alone until the user performs the required action and the condition is cleared. Continue independent actionable work.",
        "\nLeave todos waiting on still-running background tasks alone until their dependencies finish. Leave externally blocked todos alone until their review deadlines or an explicit blocker update. Leave todos marked Completely blocked alone until the condition is cleared. Continue independent actionable work.",
    ] {
        let message = format!("{prefix}{suffix}");
        assert!(is_auto_poke_message(&message));
        assert_eq!(
            auto_poke_display_summary(&message),
            Some("Auto-poking: incomplete todos...")
        );
    }
}

#[test]
fn todo_adoption_nudge_fires_after_three_tool_calls_without_todos() {
    assert!(!todo_adoption_nudge_due(
        ["bash", "read", "edit"],
        false,
        false
    ));
    assert!(todo_adoption_nudge_due(
        ["bash", "read", "edit", "bash"],
        false,
        false
    ));
    assert!(!todo_adoption_nudge_due(
        ["bash", "todo", "edit", "bash"],
        false,
        false
    ));
    assert!(!todo_adoption_nudge_due(
        ["bash", "read", "edit", "bash"],
        true,
        false
    ));
    assert!(!todo_adoption_nudge_due(
        ["bash", "read", "edit", "bash"],
        false,
        true
    ));
    assert!(is_auto_poke_message(TODO_ADOPTION_NUDGE_MESSAGE));
    assert!(auto_poke_display_summary(TODO_ADOPTION_NUDGE_MESSAGE).is_some());
}
