use super::*;
use ratatui::{Terminal, backend::TestBackend};

fn member(index: usize, status: &str) -> crate::protocol::SwarmMemberStatus {
    serde_json::from_value(serde_json::json!({
        "session_id": format!("worker-{index}"), "friendly_name": format!("worker-{index}"),
        "status": status, "task_label": format!("AGENT_ACTION_{index}"),
        "runtime": {"live_status": {"phase": "running_tool", "tool_name": "bash", "tool_intent": format!("AGENT_ACTIVITY_{index}")}},
        "todo_items": [{"content": format!("ACTIVE_STEP_{index}"), "status": "in_progress",
            "tool_intents": [{"tool_name": "bash", "intent": format!("AGENT_ACTIVITY_{index}"),
                "status": "running", "progress": {"current": index, "total": 7, "unit": "files"}},
                {"tool_name": "bash", "intent": "OTHER_TOOL", "status": "running",
                    "progress": {"current": 99, "total": 100}}]}]
    }))
    .unwrap()
}

fn state() -> TestState {
    let members = vec![member(1, "running"), member(2, "running")];
    let agents: Vec<_> = members.iter().map(TodoCardAgent::from_member).collect();
    TestState {
        input: "PROMPT_FIRST\nPROMPT_LAST".into(), cursor_pos: 24,
        suppress_info_widgets: true,
        display_messages: vec![DisplayMessage::assistant("Transcript text")], messages_version: 1,
        pinned_todos_payload: Some(serde_json::json!({
            "todos": [
                {"id": "a", "content": "TASK_A", "status": "in_progress", "priority": "high", "assigned_to": "worker-1"},
                {"id": "b", "content": "TASK_B", "status": "pending", "priority": "high", "assigned_to": "worker-2"}
            ], "agents": agents
        }).to_string()),
        swarm_members: members,
        ..Default::default()
    }
}

fn render(state: &TestState, width: u16, height: u16) -> Vec<String> {
    clear_flicker_frame_history_for_tests();
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| crate::tui::ui::draw(frame, state))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

#[test]
fn agent_footer_is_below_multiline_prompt_and_todo_titles_survive() {
    super::pinned_todo_regressions::with_pinned_todos_config(|| {
        let state = state();
        let before = state.pinned_todos_payload.clone();
        for (width, height) in [(40, 18), (80, 30), (100, 50)] {
            let rows = render(&state, width, height);
            let text = rows.join("\n");
            let prompt = rows
                .iter()
                .position(|row| row.contains("PROMPT_LAST"))
                .unwrap();
            for title in ["TASK_A", "TASK_B"] {
                assert!(
                    rows[..prompt].iter().any(|row| row.contains(title)),
                    "{text}"
                );
            }
            for worker in ["worker-1", "worker-2"] {
                assert!(
                    rows.iter().position(|row| row.contains(worker)).unwrap() > prompt,
                    "{text}"
                );
                assert_eq!(text.matches(worker).count(), 1, "{text}");
            }
            if width >= 100 {
                for index in [1, 2] {
                    let intent = format!("AGENT_ACTIVITY_{index}");
                    let activity_rows: Vec<_> = rows
                        .iter()
                        .enumerate()
                        .filter(|(_, row)| row.contains(&intent))
                        .collect();
                    assert_eq!(
                        activity_rows.len(),
                        1,
                        "actual live activity must render once: {text}"
                    );
                    let (at, row) = activity_rows[0];
                    assert!(
                        at > prompt
                            && row.contains("bash")
                            && row.contains(&format!("{index}/7"))
                            && !row.contains("99/100"),
                        "{text}"
                    );
                }
            }
            assert!(
                !rows[..prompt]
                    .iter()
                    .any(|row| row.contains("AGENT_ACTIVITY")),
                "{text}"
            );
        }
        assert_eq!(state.pinned_todos_payload, before);
    });
}

#[test]
fn agent_footer_progress_requires_current_matching_tool_identity() {
    super::pinned_todo_regressions::with_pinned_todos_config(|| {
        for (name, intent, peer_name, expected) in [
            (None, None, "bash", None),
            (Some(""), Some(" \t"), "bash", None),
            (None, Some("AGENT_ACTIVITY_1"), "bash", Some("1/7")),
            (Some(" \t"), Some("AGENT_ACTIVITY_1"), "bash", Some("1/7")),
            (Some("bash"), None, "bash", None),
            (Some("bash"), None, "bash-other", Some("1/7")),
            (Some("bash"), Some(" "), "bash-other", Some("1/7")),
            (Some("bash"), Some("AGENT_ACTIVITY_1"), "bash", Some("1/7")),
            (None, Some("AGENT_ACTIVITY"), "bash", None),
            (Some("ba"), None, "bash", None),
        ] {
            let mut state = state();
            state.swarm_members.truncate(1);
            let worker = &mut state.swarm_members[0];
            let live = worker.runtime.live_status.as_mut().unwrap();
            live.tool_name = name.map(str::to_owned);
            live.tool_intent = intent.map(str::to_owned);
            worker.todo_items[0].tool_intents[1].tool_name = peer_name.into();
            let unrelated = serde_json::from_value(serde_json::json!({
                "content":"UNRELATED_TODO", "status":"in_progress", "tool_intents":[{
                    "tool_name":"bash-other", "intent":"AGENT_ACTIVITY_1-other",
                    "status":"running", "progress":{"current":99,"total":100}
                }]
            }))
            .unwrap();
            if name.is_none_or(|value| value.trim().is_empty())
                && intent.is_none_or(|value| value.trim().is_empty())
            {
                // ToolDone clears the current identity while another tool can keep running.
                live.phase = "sending".into();
                worker.todo_items = vec![unrelated];
            } else {
                worker.todo_items.insert(0, unrelated);
            }
            let text = crate::tui::ui::agent_footer::lines(&state, 200, 6)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                !text.contains("99/100"),
                "name={name:?} intent={intent:?}: {text}"
            );
            assert_eq!(
                text.contains("1/7"),
                expected.is_some(),
                "name={name:?} intent={intent:?}: {text}"
            );
        }
    });
}

#[test]
fn agent_footer_does_not_spend_checklist_budget_on_agent_rows() {
    super::pinned_todo_regressions::with_pinned_todos_config(|| {
        let mut state = state();
        state.pinned_todos_payload = Some(serde_json::json!({"todos": (0..20).map(|i| {
            serde_json::json!({"id": i.to_string(), "content": format!("VISIBLE_TASK_{i:02}"), "status": "pending", "priority": "high"})
        }).collect::<Vec<_>>()}).to_string());
        for height in [14, 18, 24, 40] {
            let tasks = |state: &TestState| {
                render(state, 80, height)
                    .into_iter()
                    .filter(|row| row.contains("VISIBLE_TASK_"))
                    .collect::<Vec<_>>()
            };
            state.swarm_members = vec![member(1, "running")];
            let before = tasks(&state);
            assert!(!before.is_empty(), "height={height}");
            if height == 40 {
                assert!(before.len() >= 5, "{before:?}");
            }
            state.swarm_members = (0..12).map(|i| member(i, "running")).collect();
            assert_eq!(
                before,
                tasks(&state),
                "checklist changed at height {height}"
            );
        }
    });
}

#[test]
fn agent_footer_prioritizes_active_work_and_clips_unicode_and_controls() {
    super::pinned_todo_regressions::with_pinned_todos_config(|| {
        let mut state = state();
        state.swarm_members = (0..12).map(|i| member(i, "completed")).collect();
        state.background_task_rows = vec![crate::tui::BackgroundTaskRow {
            task_id: "active".into(),
            label: "subagent: ACTIVE 職場👩‍💻\nwork\tend".into(),
            status: crate::tui::BackgroundTaskRowStatus::Running,
            percent: Some(42.0),
            completed_at: None,
        }];
        for width in [0, 1, 4, 8, 16, 24, 40, 80] {
            for budget in [0, 1, 6] {
                let lines = crate::tui::ui::agent_footer::lines(&state, width, budget);
                assert!(lines.len() <= budget);
                for line in &lines {
                    assert!(line.width() <= width as usize, "width={width}: {line}");
                    assert!(!line.to_string().chars().any(char::is_control), "{line}");
                    assert!(!line.to_string().contains("/tasks"));
                }
                if width >= 24 && budget > 0 {
                    assert!(lines[0].to_string().contains("ACTIVE"));
                }
            }
            for height in [1, 4, 8, 12] {
                let _rows = render(&state, width.max(1), height);
            }
        }
        assert!(
            crate::tui::ui::agent_footer::lines(&state, 80, 6)[0]
                .to_string()
                .contains("42%")
        );
        state.inline_interactive_state = Some(crate::tui::InlineInteractiveState {
            kind: crate::tui::PickerKind::Login,
            filtered: Vec::new(),
            selected: 0,
            column: 0,
            filter: String::new(),
            preview: false,
            entries: Vec::new(),
        });
        assert!(crate::tui::ui::inline_ui::inline_ui_height(&state) > 0);
        assert!(!render(&state, 80, 24).join("\n").contains("AGENT_ACTION_"));
        assert!(!render(&state, 80, 24).join("\n").contains("AGENT_ACTIVITY"));
    });
}

#[test]
fn agent_footer_preserves_pinned_worker_failures_waits_and_task_progress() {
    super::pinned_todo_regressions::with_pinned_todos_config(|| {
        let mut state = state();
        for (status, field, reason) in [
            ("failed", "activity", "FAIL_REASON"),
            ("waiting", "wait_reason", "WAIT_REASON"),
        ] {
            state.pinned_todos_payload = Some(serde_json::json!({
                "todos": [{"id": "a", "content": "REAL_TASK_TITLE", "status": "in_progress", "priority": "high", "assigned_to": "worker-1"}],
                "agents": [{"session_id": "worker-1", "status": status, (field): reason, "todo_statuses": ["completed", "in_progress", "pending"], "wait_age_secs": 120}]
            }).to_string());
            let (rows, _) = viewport::pinned_todo_band_lines(&state, 120, 40);
            let text = rows
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.contains("REAL_TASK_TITLE") && text.contains(reason),
                "{text}"
            );
        }
    });
}

#[test]
fn agent_footer_tool_intent_and_progress_are_one_bounded_row_below_composer() {
    super::pinned_todo_regressions::with_pinned_todos_config(|| {
        let mut state = state();
        let intent = "Inspect\n generated\t界 artifact";
        let worker = &mut state.swarm_members[0];
        worker.runtime.live_status.as_mut().unwrap().tool_intent = Some(intent.into());
        worker.todo_items[0].tool_intents[0].intent = intent.into();
        for width in [1, 8, 24, 40, 80, 160] {
            let lines = crate::tui::ui::agent_footer::lines(&state, width, 6);
            assert_eq!(lines.len(), if width < 8 { 0 } else { 2 });
            for line in lines {
                assert!(line.width() <= width as usize);
                assert!(!line.to_string().chars().any(char::is_control));
            }
        }
        let rows = render(&state, 160, 30);
        let prompt = rows
            .iter()
            .position(|row| row.contains("PROMPT_LAST"))
            .unwrap();
        let matches: Vec<_> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.contains("Inspect"))
            .collect();
        assert_eq!(matches.len(), 1, "{rows:?}");
        let (at, row) = matches[0];
        let activity = row.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            at > prompt
                && row.contains("bash")
                && row.contains("generated")
                && activity.contains("界 artifact")
                && row.contains("1/7"),
            "{rows:?}"
        );
    });
}
