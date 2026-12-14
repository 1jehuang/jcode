use super::*;

fn tool(code: &str) -> ToolCall {
    ToolCall {
        id: "codemode-preview".into(),
        name: "codemode".into(),
        input: serde_json::json!({"code": code}),
        intent: Some("Inspect project files".into()),
        thought_signature: None,
    }
}

#[test]
fn codemode_source_hidden_on_success_and_failure() {
    let _guard = viewport_snapshot_test_lock();
    for content in ["result: 1", "error: TypeError: example"] {
        let msg = DisplayMessage {
            role: "tool".into(),
            content: content.into(),
            tool_calls: vec![],
            duration_secs: None,
            title: None,
            tool_data: Some(tool("return 1")),
        };
        let lines = messages::render_tool_message(&msg, 100, crate::config::DiffDisplayMode::Off);
        let all = lines
            .iter()
            .map(extract_line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!all.contains("return 1"), "{all}");
        assert!(all.contains("Inspect project files"), "{all}");
        if content.starts_with("error:") {
            assert!(all.contains("TypeError"), "{all}");
        }
    }
}

#[test]
fn codemode_source_hidden_while_running_and_streaming() {
    let _guard = viewport_snapshot_test_lock();
    for centered in [false, true] {
        let mut state = TestState {
            status: ProcessingStatus::RunningTool("codemode".into()),
            streaming_tools: vec![tool("return 1")],
            centered_mode: centered,
            ..Default::default()
        };
        let render = |state: &TestState| {
            prepare::prepare_messages(state, 80, 30)
                .materialize_all_lines()
                .iter()
                .map(extract_line_text)
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(!render(&state).contains("return 1"));
        state.status = ProcessingStatus::Streaming;
        assert!(!render(&state).contains("return 1"));
        state.streaming_tools[0] = tool("return 2");
        let updated = render(&state);
        assert!(!updated.contains("return 2"), "{updated}");
        assert!(!updated.contains("return 1"));
        state.status = ProcessingStatus::Idle;
        assert!(!render(&state).contains("return 2"));
    }
}
