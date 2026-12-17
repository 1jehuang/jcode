use super::*;

#[test]
fn background_errors_share_cause_selection_and_deduplicate_exit_codes() {
    for (preview, expected) in [
        (
            "Error: [bash] Error: Command exited with code 101\n[stderr] error[E0308]: mismatched types",
            "exit 101 · [E0308]: mismatched types",
        ),
        (
            "Error: [bash] Error: Command exited with code 101",
            "exit 101",
        ),
        (
            "justrust: FAILED (exit 101) in 1.5s\n  more    `justrust log 20260101-121212123-1234` full output",
            "exit 101 · justrust log 20260101-121212123-1234",
        ),
    ] {
        let msg = DisplayMessage::background_task(format!(
            "**Background task** `logged-bg` · `bash` · ✗ failed · 1.0s · exit 101\n\n```text\n{preview}\n```\n\n_Full output:_ `bg action=\"output\" task_id=\"logged-bg\"`"
        ));
        let lines = render_background_task_message(&msg, 160, crate::config::DiffDisplayMode::Off);
        let reason = extract_line_text(&lines[1]);
        assert!(reason.ends_with(expected), "{reason}");
        assert_eq!(reason.matches("exit 101").count(), 1, "{reason}");
        assert_eq!(extract_line_text(&lines[0]).find('✗'), reason.find('╰'));
    }
}

#[test]
fn background_explicit_failure_reason_survives_without_prefix_or_preview() {
    let msg = DisplayMessage::background_task(
        "**Background task** `reason-only` · `bash` · ✗ failed · 1.0s · exit 1\n\n_Failure:_ permission denied\n\n_No output captured._\n\n_Full output:_ `bg action=\"output\" task_id=\"reason-only\"`",
    );
    let lines = render_background_task_message(&msg, 100, crate::config::DiffDisplayMode::Off);
    assert!(extract_line_text(&lines[1]).ends_with("exit 1 · permission denied"));
}

#[test]
fn tool_failure_reason_handles_exit_codes_fallback_and_unicode_widths() {
    for (content, expected) in [
        (
            "details\n--- Command finished with exit code: 17 ---",
            "exit 17",
        ),
        (
            "[apply_patch] ✗ 文件: Failed to find expected lines\nlarge diff",
            "Failed to find expected lines",
        ),
        (
            "\u{1b}[31mError: 文件 e\u{301} missing\u{1b}[0m\nmore detail",
            "文件 e\u{301} missing",
        ),
        (
            "[tool timing: start=2026-10-23T00:00:00Z]\n[stderr] warning: unused variable\n[stderr] error[E0308]: mismatched types\n--- Command finished with exit code: 101 ---",
            "[E0308]: mismatched types",
        ),
        (
            "[tool timing: start=2026-10-23T00:00:00Z]\n[stderr] Error: permission denied",
            "permission denied",
        ),
    ] {
        let summary = tools_ui::tool_failure_reason(None, content).unwrap();
        let reason = compact_failure_line(&summary, 120, 4);
        let text = extract_line_text(&reason);
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains('\u{1b}'));
        for width in [0, 1, 4, 8, 16, 32] {
            let line = compact_failure_line(&summary, width, 4);
            assert!(UnicodeWidthStr::width(extract_line_text(&line).as_str()) <= width);
        }
    }
}

#[test]
fn background_failure_recovers_shell_diagnostic_after_blank_lines() {
    let raw = "**Background task** `bg-shell` · `bash` · ✗ failed · 0.1s · exit n/a\n\n```text\n[stderr] warning: unused variable\n\n[stderr] \x1b[31mbash: line 1: missing-tool: command not found\x1b[0m\n\n--- Command finished with exit code: 127 ---\n```\n\n_Full output:_ `bg action=\"output\" task_id=\"bg-shell\"`";
    for raw in [raw.to_owned(), raw.replace('\n', "\r\n")] {
        let msg = DisplayMessage::background_task(raw.clone());
        let lines = render_background_task_message(&msg, 100, crate::config::DiffDisplayMode::Off);
        assert_eq!(lines.len(), 2);
        let reason = extract_line_text(&lines[1]);
        assert!(reason.contains("╰─exit 127 · "), "{reason}");
        assert!(reason.contains("missing-tool"), "{reason}");
        assert!(reason.contains("command not found"), "{reason}");
        assert!(!reason.contains('\x1b') && !reason.contains("warning"));
        assert_eq!(msg.content, raw);
    }
}

#[test]
fn background_failure_prefers_concrete_diagnostics_and_reconciles_exits() {
    for (label, body, expected) in [
        (
            "exit 101",
            "_Failure:_ error: could not compile `demo`\n\n```text\n[stderr] error[E0308]: mismatched types\n\n[stderr] error: could not compile `demo`\n```",
            "exit 101 · [E0308]: mismatched types",
        ),
        (
            "exit n/a",
            "```text\n\n--- Command finished with exit code: 3 ---\n```",
            "exit 3",
        ),
        (
            "exit 2",
            "```text\n--- Command finished with exit code: 3 ---\n```",
            "exit 2",
        ),
        (
            "exit 101",
            "```text\n[stderr] warning: unused variable\n[stderr] Compiling demo...\n```",
            "exit 101 · no diagnostic in preview · see full output",
        ),
    ] {
        let msg = DisplayMessage::background_task(format!(
            "**Background task** `bg-test` · `bash` · ✗ failed · 0.1s · {label}\n\n{body}\n\n_Full output:_ `bg action=\"output\" task_id=\"bg-test\"`"
        ));
        let lines = render_background_task_message(&msg, 100, crate::config::DiffDisplayMode::Off);
        let reason = extract_line_text(&lines[1]);
        assert_eq!(reason.trim(), format!("╰─{expected}"));
    }
}
