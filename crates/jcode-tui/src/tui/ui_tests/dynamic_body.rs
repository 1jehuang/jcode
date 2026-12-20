use super::*;

struct CachedFrames;

impl CachedFrames {
    fn enable() -> Self {
        prepare::set_prep_cache_enabled_for_tests(true);
        Self
    }
}

impl Drop for CachedFrames {
    fn drop(&mut self) {
        prepare::set_prep_cache_enabled_for_tests(false);
    }
}

fn spawn(id: &str) -> DisplayMessage {
    DisplayMessage::tool(
        format!("[swarm] Spawned new agent: {id}"),
        ToolCall {
            id: format!("spawn-{id}"),
            name: "swarm".into(),
            input: serde_json::json!({"action":"spawn", "label":"API reviewer"}),
            ..Default::default()
        },
    )
}

fn assert_live_body(state: &TestState, width: u16) -> Arc<PreparedMessages> {
    let frame = prepare::prepare_messages(state, width, 40);
    let body = &frame
        .sections
        .iter()
        .find(|s| s.kind == PreparedSectionKind::Body)
        .unwrap()
        .prepared;
    let full = prepare::prepare_body(state, width, false);
    assert_eq!(body.wrapped_lines, full.wrapped_lines);
    assert_eq!(body.wrapped_plain_lines, full.wrapped_plain_lines);
    assert_eq!(body.raw_plain_lines, full.raw_plain_lines);
    assert_eq!(body.wrapped_copy_offsets, full.wrapped_copy_offsets);
    assert_eq!(body.message_boundaries, full.message_boundaries);
    assert_eq!(body.wrapped_user_indices, full.wrapped_user_indices);
    assert_eq!(
        body.wrapped_user_prompt_starts,
        full.wrapped_user_prompt_starts
    );
    assert_eq!(body.wrapped_user_prompt_ends, full.wrapped_user_prompt_ends);
    assert_eq!(body.user_prompt_texts, full.user_prompt_texts);
    let map = |m: &WrappedLineMap| (m.raw_line, m.start_col, m.end_col);
    assert!(
        body.wrapped_line_map
            .iter()
            .map(map)
            .eq(full.wrapped_line_map.iter().map(map))
    );
    let copy = |t: &CopyTarget| {
        (
            t.kind.clone(),
            t.content.clone(),
            t.start_line,
            t.end_line,
            t.badge_line,
        )
    };
    assert!(
        body.copy_targets
            .iter()
            .map(copy)
            .eq(full.copy_targets.iter().map(copy))
    );
    assert_eq!(
        format!("{:?}", body.edit_tool_ranges),
        format!("{:?}", full.edit_tool_ranges)
    );
    body.clone()
}

#[test]
fn dynamic_body_refresh_matches_full_for_cards_and_expansion() {
    let _lock = viewport_snapshot_test_lock();
    let _cache = CachedFrames::enable();
    for width in [8, 23, 119] {
        let mut legacy = spawn("missing");
        legacy.tool_data.as_mut().unwrap().name = "communicate".into();
        let collapsed =
            jcode_tui_messages::encode_collapsible_swarm_content("summary", "expanded message");
        let mut state = TestState {
            messages_version: 200_000,
            centered_mode: width == 23,
            display_messages: vec![
                DisplayMessage::user("review"),
                spawn("visible"),
                DisplayMessage::assistant("```rust\nlet a = 42;\n```"),
                legacy,
                DisplayMessage::swarm("DM from fox", "hidden"),
                DisplayMessage::swarm("DM from cow", &collapsed),
                DisplayMessage::tool(
                    "success",
                    ToolCall {
                        name: "edit".into(),
                        id: "edit-1".into(),
                        input: serde_json::json!({"file_path":"example.rs"}),
                        ..Default::default()
                    },
                ),
            ],
            swarm_members: vec![chat_swarm_member("visible")],
            ..Default::default()
        };
        let original = assert_live_body(&state, width);
        state.swarm_members[0].runtime.elapsed_secs = Some(100);
        assert!(Arc::ptr_eq(&original, &assert_live_body(&state, width)));
        state.swarm_members[0].runtime.wait_reason = Some("held".into());
        assert_live_body(&state, width);
        assert_eq!(body_last_path_for_tests(), ("live_rows".into(), Some(7)));
        state.swarm_members[0].runtime.model = Some("new-model".into());
        assert_live_body(&state, width);
        state.swarm_members[0].status = "done".into();
        state.swarm_members[0].friendly_name = Some("fox".into());
        assert_live_body(&state, width);
        // A duplicate label removes the fallback card but not the exact one.
        state.swarm_members.push(chat_swarm_member("other"));
        assert_live_body(&state, width);
        state.swarm_members.pop();
        assert_live_body(&state, width);
        state.swarm_members[0].task_label = Some("新的任务".into());
        state.display_messages[5].content =
            jcode_tui_messages::toggle_collapsible_swarm_content(&collapsed).unwrap();
        state.messages_version += 1;
        assert_live_body(&state, width);
        state.swarm_members.clear();
        assert_live_body(&state, width);
        // Pending prompts change the baked-in rainbow prompt numbers.
        state.swarm_members.push(chat_swarm_member("visible"));
        state.queued_messages.push("queued prompt".into());
        assert_live_body(&state, width);
        assert_eq!(body_last_path_for_tests().0, "full");
    }
}

#[test]
fn dynamic_body_refresh_updates_only_the_current_footer() {
    let _lock = viewport_snapshot_test_lock();
    let _cache = CachedFrames::enable();
    for width in [17, 113] {
        let mut state = TestState {
            messages_version: 300_000,
            display_messages: vec![
                DisplayMessage::assistant("answer"),
                DisplayMessage::meta("8s · 23 tokens"),
            ],
            status: ProcessingStatus::Idle,
            ..Default::default()
        };
        assert_live_body(&state, width);
        for seconds in [60, 3_680, 90_000] {
            state.time_since_last_response = Some(Duration::from_secs(seconds));
            assert_live_body(&state, width);
            assert_eq!(body_last_path_for_tests(), ("live_rows".into(), Some(1)));
        }
        state
            .display_messages
            .push(DisplayMessage::assistant("follow-up"));
        state.messages_version += 1;
        assert_live_body(&state, width);
        state.display_messages.pop();
        state.messages_version += 1;
        assert_live_body(&state, width);
        state.status = ProcessingStatus::Streaming;
        assert_live_body(&state, width);
    }
}

#[test]
#[ignore = "long transcript timing probe"]
fn dynamic_body_cache_perf() {
    let _lock = viewport_snapshot_test_lock();
    let _cache = CachedFrames::enable();
    let mut state = TestState {
        display_messages: (0..12_000)
            .map(|i| match i % 4 {
                0 => DisplayMessage::user(format!("Check progress {i}")),
                1 => DisplayMessage::assistant(format!("Checking **task** {i}.")),
                _ => DisplayMessage::tool(
                    format!("result {i}: {}", "word ".repeat(50)),
                    ToolCall {
                        id: format!("tool-{i}"),
                        name: "bash".into(),
                        input: serde_json::json!({"command":"echo done"}),
                        ..Default::default()
                    },
                ),
            })
            .collect(),
        swarm_members: vec![chat_swarm_member("visible"), chat_swarm_member("other")],
        messages_version: 100_000,
        status: ProcessingStatus::Streaming,
        ..Default::default()
    };
    state.display_messages.insert(6_000, spawn("visible"));
    for series in ["unrelated", "visible", "visible+append", "age"] {
        if series == "age" {
            state
                .display_messages
                .push(DisplayMessage::meta("12s · 200 tokens"));
            state.messages_version += 1;
            state.status = ProcessingStatus::Idle;
        }
        drop(prepare::prepare_messages(&state, 100, 40));
        let mut samples = Vec::new();
        for (i, status) in ["idle", "running", "done", "failed", "running"]
            .into_iter()
            .enumerate()
        {
            if series == "age" {
                state.time_since_last_response = Some(Duration::from_secs(60 * (i as u64 + 1)));
            } else {
                state.swarm_members[usize::from(series == "unrelated")].status = status.into();
                if series == "visible+append" {
                    state
                        .display_messages
                        .push(DisplayMessage::assistant(format!("step {i}")));
                    state.messages_version += 1;
                }
            }
            let start = Instant::now();
            drop(prepare::prepare_messages(&state, 100, 40));
            samples.push((start.elapsed(), body_last_path_for_tests().0));
        }
        samples.sort();
        eprintln!(
            "{series}: p50 {:?}, samples {samples:?}",
            samples[samples.len() / 2]
        );
    }
}
