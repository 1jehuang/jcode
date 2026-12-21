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
    let rows = wrapped_row_texts(&body);
    assert_eq!(body.copy_targets.len(), 1, "{rows:?}");
    let target = &body.copy_targets[0];
    assert_eq!(target.content.as_ref(), raw);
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

#[test]
fn restored_failure_without_call_metadata_stays_visible_and_copyable() {
    let _lock = viewport_snapshot_test_lock();
    let raw = "Error: [read] permission denied\nfull diagnostic";
    let state = TestState {
        display_messages: vec![DisplayMessage::tool_text(raw)],
        ..Default::default()
    };
    let body = prepare::prepare_body(&state, 90, false);
    let rows = wrapped_row_texts(&body);
    assert!(rows.iter().any(|r| r.contains('✗')), "{rows:?}");
    assert!(
        rows.iter().any(|r| r.contains("╰─permission denied")),
        "{rows:?}"
    );
    assert_eq!(body.copy_targets.len(), 1);
    assert_eq!(body.copy_targets[0].content.as_ref(), raw);
}

#[test]
fn restored_batch_without_input_recovers_child_causes_and_copy_badge() {
    let _lock = viewport_snapshot_test_lock();
    let raw = "[batch] [tool timing: duration=20ms] --- [1] bash ---\r\ncat: f: Permission denied\r\nExit code: 1\r\n\r\n--- [2] bash ---\r\nerror: printed\r\nExit code: 0\r\n\r\nCompleted: 2 succeeded, 0 failed";
    let state = TestState {
        display_messages: vec![DisplayMessage::tool(
            raw,
            ToolCall {
                name: "batch".into(),
                ..Default::default()
            },
        )],
        ..Default::default()
    };
    let body = prepare::prepare_body(&state, 90, false);
    let rows = wrapped_row_texts(&body);
    assert!(
        rows.iter().any(|r| r.contains("⚠ batch 1/2 succeeded")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|r| r.contains("✗ bash")), "{rows:?}");
    assert!(
        rows.iter()
            .any(|r| r.contains("╰─cat: f: Permission denied")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|r| r.contains("✓ bash")), "{rows:?}");
    assert_eq!(body.copy_targets.len(), 1);
    assert_eq!(body.copy_targets[0].content.as_ref(), raw);
}

#[test]
fn restored_batch_placeholder_does_not_turn_clipped_shell_output_green() {
    let _lock = viewport_snapshot_test_lock();
    let raw = "--- [1] bash ---\nsetup...\n(truncated)\n\n--- [2] read ---\nError: file not found\n\nCompleted: 1 succeeded, 1 failed";
    let state = TestState {
        display_messages: vec![DisplayMessage::tool(
            raw,
            ToolCall {
                name: "tool".into(),
                ..Default::default()
            },
        )],
        ..Default::default()
    };
    let body = prepare::prepare_body(&state, 90, false);
    let rows = wrapped_row_texts(&body).join("\n");
    assert!(
        rows.contains("⚠ batch") && rows.contains("? bash"),
        "{rows}"
    );
    assert!(
        rows.contains("✗ read") && rows.contains("╰─file not found"),
        "{rows}"
    );
    assert_eq!(body.copy_targets[0].content.as_ref(), raw);
}

#[test]
fn partial_batch_shows_the_outer_error_and_known_sibling_receipts() {
    let _lock = viewport_snapshot_test_lock();
    let raw = "Error: [batch] Tool outcome unknown: Missing batch receipts. Do not repeat the batch.\n\n--- [1] read ---\nok\n\n--- [2] edit ---\nError: Tool outcome unknown: disconnected\n\nCompleted: 1 succeeded, 1 failed";
    let state = TestState {
        display_messages: vec![DisplayMessage::tool(
            raw,
            ToolCall {
                name: "batch".into(),
                input: serde_json::json!({"tool_calls":[{"tool":"read"},{"tool":"edit"}]}),
                ..Default::default()
            },
        )],
        ..Default::default()
    };
    let body = prepare::prepare_body(&state, 110, false);
    let rows = wrapped_row_texts(&body).join("\n");
    assert!(rows.contains("Do not repeat the batch"), "{rows}");
    assert!(rows.contains("✓ read") && rows.contains("✗ edit"), "{rows}");
    assert!(
        rows.contains("╰─Tool outcome unknown: disconnected"),
        "{rows}"
    );
    assert_eq!(body.copy_targets.len(), 1);
    assert_eq!(body.copy_targets[0].content.as_ref(), raw);
}
