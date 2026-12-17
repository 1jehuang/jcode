//! Focused error rows regression tests.
use super::*;

#[test]
fn test_prepare_messages_keeps_multiline_error_rows() {
    let state = TestState {
        display_messages: vec![DisplayMessage::error(
            "/cloud failed. Nothing moved.\n\nError: remote failed\nCaused by:\n    host down",
        )],
        ..Default::default()
    };
    let rendered = prepare::prepare_messages(&state, 110, 30)
        .materialize_all_lines()
        .iter()
        .map(extract_line_text)
        .collect::<Vec<_>>();
    let all = rendered.join("\n");
    let first = rendered
        .iter()
        .position(|line| line.contains("✗ /cloud failed. Nothing moved."))
        .unwrap_or_else(|| panic!("missing headline: {all}"));
    let error = rendered
        .iter()
        .position(|line| line.contains("Error: remote failed"))
        .unwrap_or_else(|| panic!("missing error row: {all}"));
    let cause = rendered
        .iter()
        .position(|line| line.contains("    host down"))
        .unwrap_or_else(|| panic!("missing cause row: {all}"));
    assert!(first < error && error < cause, "rows collapsed: {all}");
    assert!(!rendered[first].contains("Error:"), "rows collapsed: {all}");
}

#[test]
fn cloud_failure_reason_is_visible_in_rendered_chat() {
    for width in [40, 100] {
        let state = TestState {
            display_messages: vec![DisplayMessage::error(
                "/cloud failed. Reason: Unreturned cloud changes would be overwritten. Recover the earlier session first.\n\nError: remote receive failed",
            )],
            ..Default::default()
        };
        let rendered = prepare::prepare_messages(&state, width, 40)
            .materialize_all_lines()
            .iter()
            .map(extract_line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("Reason:"), "{rendered}");
        assert!(rendered.contains("session first."), "{rendered}");
    }
}

#[test]
fn account_router_is_inline_only_on_marked_turn_error() {
    for marked in [true, false] {
        let mut notice = DisplayMessage::error("Failed turn");
        notice.title = marked.then(|| "Account router".to_string());
        let state = TestState {
            display_messages: vec![notice],
            ..Default::default()
        };
        let rendered = prepare::prepare_messages(&state, 55, 40)
            .materialize_all_lines()
            .iter()
            .map(extract_line_text)
            .collect::<Vec<_>>();
        let err = rendered
            .iter()
            .position(|line| line.contains("✗ Failed turn"))
            .unwrap();
        assert_eq!(
            rendered[err + 1..]
                .iter()
                .filter(|row| row.contains("Account router"))
                .count(),
            usize::from(marked)
        );
    }
}

#[test]
fn prepared_tool_rows_and_copy_targets_agree_on_printed_and_real_errors() {
    let _lock = viewport_snapshot_test_lock();
    let batch = |id: &str, first: &str| {
        DisplayMessage::tool(
            format!(
                "--- [1] bash ---\n{first}\n\n--- [2] bash ---\nerror: old log entry\nExit code: 0\n\nCompleted: 2 succeeded, 0 failed"
            ),
            ToolCall {
                id: id.into(),
                name: "batch".into(),
                input: serde_json::json!({"tool_calls": [
                    {"tool": "bash", "parameters": {"command": "rg clue"}},
                    {"name": "bash", "command": "cat build.log"}
                ]}),
                ..Default::default()
            },
        )
    };
    let printed = DisplayMessage::tool(
        "error: Option<String>,",
        ToolCall {
            id: "printed-field".into(),
            name: "read".into(),
            input: serde_json::json!({"file_path": "src/lib.rs"}),
            ..Default::default()
        },
    );
    let failed = batch("failed-search", "Exit code: 1");
    let raw = failed.content.clone();
    let state = TestState {
        display_messages: vec![
            printed,
            batch("printed-log", "error: compiler output"),
            failed,
        ],
        ..Default::default()
    };
    let body = prepare::prepare_body(&state, 110, false);
    let rows = &body.wrapped_plain_lines;
    assert_eq!(body.copy_targets.len(), 1, "{rows:?}");
    let target = &body.copy_targets[0];
    assert_eq!(target.content, raw);
    assert!(
        rows[target.badge_line].contains("⚠ batch 1/2 succeeded"),
        "{rows:?}"
    );
    assert_eq!(
        rows.iter().filter(|row| row.contains('✗')).count(),
        1,
        "{rows:?}"
    );
    assert!(
        rows[target.start_line..target.end_line]
            .iter()
            .any(|row| row.contains("╰─no matches · exit 1")),
        "{rows:?}"
    );
}
