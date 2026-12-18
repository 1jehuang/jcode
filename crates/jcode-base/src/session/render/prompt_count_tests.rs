use super::*;
use crate::session::StoredCompactionState;

fn text(value: impl Into<String>) -> ContentBlock {
    ContentBlock::Text {
        text: value.into(),
        cache_control: None,
    }
}

fn compacted_tool_session(turns: usize) -> Session {
    let mut session = Session::create_with_id("prompt-count-regression".into(), None, None);
    for turn in 0..turns {
        session.add_message(Role::User, vec![text(format!("prompt {turn}"))]);
        for tool in 0..12 {
            session.add_message(
                Role::User,
                vec![ContentBlock::ToolResult {
                    tool_use_id: format!("tool-{turn}-{tool}"),
                    content: "tool output".into(),
                    is_error: None,
                }],
            );
        }
    }
    session.compaction = Some(
        StoredCompactionState {
            summary_text: "summary".into(),
            openai_encrypted_content: None,
            covers_up_to_turn: turns,
            original_turn_count: turns,
            compacted_count: session.messages.len(),
        }
        .into(),
    );
    session.add_message(Role::User, vec![text("current prompt")]);
    session
}

#[test]
fn compacted_tool_results_are_not_hidden_user_prompts_or_turn_boundaries() {
    let session = compacted_tool_session(10);
    for window in [0, 1, 64, usize::MAX] {
        let (rendered, _, info) =
            render_messages_and_images_with_compacted_history(&session, window);
        let info = info.unwrap();
        let visible_prompts = rendered
            .iter()
            .filter(|message| message.role == "user")
            .count();
        assert_eq!(
            info.hidden_user_prompts + visible_prompts,
            11,
            "window={window}"
        );
        assert!(rendered[0].content.ends_with(&format!(
            " Hidden user prompts: {}.",
            info.hidden_user_prompts
        )));
        // A partial window must snap back to a real prompt, not a tool result
        // envelope whose provider role happens to be user.
        assert_eq!(rendered[1].role, "user", "window={window}");
    }
}

#[test]
fn compacted_single_tool_heavy_turn_is_never_truncated() {
    let mut session = compacted_tool_session(1);
    let tool_result = session.messages[1].clone();
    for _ in 0..100 {
        session.messages.insert(1, tool_result.clone());
    }
    std::sync::Arc::make_mut(session.compaction.as_mut().unwrap()).compacted_count =
        session.messages.len() - 1;
    let (_, _, info) = render_messages_and_images_with_compacted_history(&session, 1);
    let info = info.unwrap();
    assert_eq!(info.hidden_user_prompts, 0);
    assert_eq!(info.remaining_messages, 0);
}

#[test]
fn compacted_synthetic_user_envelopes_do_not_count_as_prompts() {
    let mut session = compacted_tool_session(1);
    for value in [
        "<system-reminder>internal continuation</system-reminder>",
        "[Attached image associated with the preceding tool result: diagram]",
        "You have 1 incomplete todo. Keep working on them.\nActionable todos:\n- capture: Capture input",
        "[Scheduled task]\nbackground work",
    ] {
        session.add_message(Role::User, vec![text(value)]);
        assert!(
            !stored_message_is_user_turn(session.messages.last().unwrap()),
            "{value}"
        );
    }
}

#[test]
fn compacted_background_wakes_match_effective_display_role() {
    let mut session = compacted_tool_session(10);
    for content in [
        "  🐝 **Swarm await finished**\n\nAll members done.",
        "**Background task** `build` · `bash` · ✓ completed · 7.1s · exit 0\n\n_Full output:_ `bg action=output task_id=build`",
        "**Background task progress** `build` · `bash`\n\n[#####-------] 42% · Running tests (reported)",
    ] {
        assert!(crate::message::is_background_task_notification_content(
            content
        ));
        session.add_message(Role::User, vec![text(content)]);
        let wake = session.messages.pop().unwrap();
        assert!(!stored_message_is_user_turn(&wake));
        // Legacy wakes in the compacted prefix must not increase the absolute
        // prompt offset, even though they keep role=user in the raw history.
        session.messages.insert(1, wake);
        std::sync::Arc::make_mut(session.compaction.as_mut().unwrap()).compacted_count += 1;
    }
    for window in [0, 1, 64, usize::MAX] {
        let (rendered, _, info) =
            render_messages_and_images_with_compacted_history(&session, window);
        let visible_human_prompts = rendered
            .iter()
            .filter(|message| {
                message.role == "user"
                    && !crate::message::is_background_task_notification_content(&message.content)
            })
            .count();
        assert_eq!(
            info.unwrap().hidden_user_prompts + visible_human_prompts,
            11,
            "window={window}"
        );
    }
    // Ordinary human discussion of background work must still be a prompt.
    session.add_message(
        Role::User,
        vec![text("Please explain background task progress")],
    );
    assert!(stored_message_is_user_turn(
        session.messages.last().unwrap()
    ));
}

#[test]
fn todo_adoption_reminder_is_a_compact_system_row_on_resume() {
    assert_compact_reminder_on_resume(crate::todo::TODO_ADOPTION_NUDGE_MESSAGE);
}

#[test]
fn swarm_delivery_keeps_prompt_ordinals_last_input_and_wire_roles_in_sync() {
    let mut chat = Session::create_with_id("same-roles".into(), None, None);
    chat.add_message(Role::User, vec![text("Please verify")]);
    for notice in [
        "DM from worker: ready",
        "Agent release checks completed their work.\n\nFinal response:\nVerified.",
        "Agent fox stopped.\n\nNo recent assistant output was captured. Try again.",
        "Swarm wait 12345678-1234-1234-1234-123456789abc satisfied",
        "[Scheduled task]\nkeep going",
        crate::todo::SWARM_PARALLELISM_NUDGE_MESSAGE,
    ] {
        chat.add_message(Role::User, vec![text(notice)]);
    }
    chat.add_message_with_display_role(
        Role::User,
        vec![text("A typed delivery")],
        Some(StoredDisplayRole::BackgroundTask),
    );
    chat.add_message(Role::Assistant, vec![text("DM from fox: example")]);
    assert_eq!(last_user_prompt(&chat.messages), Some("Please verify"));
    assert_eq!(
        chat.messages
            .iter()
            .filter(|m| response_stats::is_user_prompt(m))
            .count(),
        1
    );
    let history = render_messages(&chat);
    assert_eq!(history.iter().filter(|m| m.role == "user").count(), 1);
    assert_eq!(history.last().unwrap().role, "assistant");
    let wire = crate::mobile_sync::wire_messages(&chat, 0);
    assert_eq!(wire[0].role, "user");
    assert!(wire[1..wire.len() - 1].iter().all(|m| m.role == "system"));
    assert_eq!(wire.last().unwrap().role, "assistant");
    assert_eq!(
        chat.messages[1].role,
        Role::User,
        "do not change provider traffic"
    );
}

#[test]
fn swarm_parallelism_reminder_is_a_compact_system_row_on_resume() {
    assert_compact_reminder_on_resume(crate::todo::SWARM_PARALLELISM_NUDGE_MESSAGE);
}

fn assert_compact_reminder_on_resume(reminder: &str) {
    let mut session = Session::create_with_id("todo-reminder".into(), None, None);
    session.add_message(Role::User, vec![text("Use the todo tool")]);
    for role in [None, Some(StoredDisplayRole::System)] {
        session.add_message_with_display_role(Role::User, vec![text(reminder)], role);
    }
    let rows = render_messages(&session);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].role, "user");
    for row in &rows[1..] {
        assert_eq!(row.role, "system");
        assert_eq!(
            row.content,
            crate::todo::auto_poke_display_summary(reminder).unwrap()
        );
    }
}
