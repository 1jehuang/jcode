#![deny(unsafe_code)]
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub use jcode_tool_types::failure::{
    ToolFailureSummary, final_exit, parse_known_tool_failure, parse_tool_failure,
};
mod shell;

#[cfg(test)]
mod diagnostic_tests;

/// Map provider-side tool names to internal display names.
/// Mirrors Registry::resolve_tool_name so TUI surfaces show friendly names.
pub fn resolve_display_tool_name(name: &str) -> &str {
    let name = name.strip_prefix("functions.").unwrap_or(name);
    match name {
        "communicate" => "swarm",
        "task" | "task_runner" => "subagent",
        "shell_exec" | "shell" | "Bash" => "bash",
        "file_read" => "read",
        "file_write" => "write",
        "file_edit" => "edit",
        "file_glob" => "glob",
        "file_grep" => "grep",
        "todo_read" | "todo_write" | "todoread" | "todowrite" => "todo",
        other => other,
    }
}

pub fn canonical_tool_name(name: &str) -> &str {
    let name = name.strip_prefix("functions.").unwrap_or(name);
    match name {
        "shell_exec" | "shell" | "Bash" => "bash",
        "communicate" => "swarm",
        "Write" => "write",
        "Edit" => "edit",
        "MultiEdit" => "multiedit",
        "Patch" => "patch",
        "ApplyPatch" => "apply_patch",
        other => other,
    }
}

pub fn is_edit_tool_name(name: &str) -> bool {
    matches!(
        canonical_tool_name(name),
        "write" | "edit" | "multiedit" | "patch" | "apply_patch" | "replace"
    )
}

/// Canonical name refined by input shape, for diff and summary rendering.
/// `edit` with an `edits` array renders like the old `multiedit`, and
/// `apply_patch` carrying a unified diff renders like the old `patch`.
pub fn edit_render_name<'a>(name: &'a str, input: &serde_json::Value) -> &'a str {
    match canonical_tool_name(name) {
        "edit" if input.get("edits").is_some_and(|edits| edits.is_array()) => "multiedit",
        "apply_patch"
            if input
                .get("patch_text")
                .and_then(|text| text.as_str())
                .is_some_and(|text| {
                    !text.contains("*** Begin Patch")
                        && text.lines().any(|line| line.starts_with("+++ "))
                }) =>
        {
            "patch"
        }
        other => other,
    }
}

fn display_prefix_by_width(s: &str, max_width: usize) -> &str {
    if max_width == 0 {
        return "";
    }
    let mut used = 0usize;
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > max_width {
            break;
        }
        used += cw;
        end = idx + ch.len_utf8();
    }
    &s[..end]
}

fn display_suffix_by_width(s: &str, max_width: usize) -> &str {
    if max_width == 0 {
        return "";
    }
    let mut used = 0usize;
    let mut start = s.len();
    for (idx, ch) in s.char_indices().rev() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > max_width {
            break;
        }
        used += cw;
        start = idx;
    }
    &s[start..]
}

pub fn truncate_middle_display(s: &str, max_width: usize) -> String {
    if UnicodeWidthStr::width(s) <= max_width {
        return s.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let remaining = max_width.saturating_sub(1);
    let head = remaining / 2 + remaining % 2;
    let tail = remaining / 2;
    format!(
        "{}…{}",
        display_prefix_by_width(s, head),
        display_suffix_by_width(s, tail)
    )
}

pub fn concise_tool_error_summary(content: &str) -> Option<String> {
    parse_tool_failure(content).map(|failure| failure.reason)
}

fn is_null(value: &serde_json::Value, key: &str) -> bool {
    value.get(key).is_some_and(serde_json::Value::is_null)
}

fn null_edit(input: &serde_json::Value) -> Option<(usize, usize)> {
    let edits = input.get("edits")?.as_array()?;
    let index = edits.iter().position(|edit| is_null(edit, "replace_all"))?;
    Some((index, edits.len()))
}

/// Completed rows discard tool payloads. Preserve just the evidence needed to
/// diagnose an explicit null, including the original edit position and count.
pub fn retain_null_argument_context(
    name: &str,
    input: &serde_json::Value,
    compact: &mut serde_json::Value,
) {
    let Some(fields) = compact.as_object_mut() else {
        return;
    };
    let key = match jcode_tool_types::resolve_tool_name(name) {
        "edit" => {
            if let Some((index, count)) = null_edit(input) {
                let mut edits = vec![serde_json::Value::Null; count];
                edits[index] = serde_json::json!({"replace_all": null});
                fields.insert("edits".into(), edits.into());
            }
            "replace_all"
        }
        "schedule" => "relevant_files",
        _ => return,
    };
    if is_null(input, key) {
        fields.insert(key.into(), serde_json::Value::Null);
    }
}

/// Serde's type error doesn't carry a field path. Name the field only when
/// both the receipt and the actual call agree. Missing keys are not nulls.
fn null_argument_reason(name: &str, input: &serde_json::Value, reason: &str) -> Option<String> {
    match (name, reason) {
        ("edit", "invalid type: null, expected a boolean") => {
            let hint = "replace_all must be true or false, not null";
            if let Some((index, _)) = null_edit(input) {
                return Some(format!("Edit {}: {hint}", index + 1));
            }
            is_null(input, "replace_all").then(|| hint.to_string())
        }
        ("schedule", "invalid type: null, expected a sequence")
            if is_null(input, "relevant_files") =>
        {
            Some("relevant_files must be a list, not null (use [] for none)".into())
        }
        _ => None,
    }
}

/// Remote clients add `[tool] ` to the original receipt. Remove only a label
/// matching this call, not an errno, task status, or arbitrary bracketed data.
pub fn tool_receipt<'a>(name: &str, content: &'a str) -> &'a str {
    use jcode_tool_types::{failure::without_timing, resolve_tool_name};
    let content = without_timing(content);
    if let Some((label, body)) = content.strip_prefix('[').and_then(|s| s.split_once(']'))
        && !name.is_empty()
        && resolve_tool_name(label) == resolve_tool_name(name)
    {
        return without_timing(body);
    }
    content
}

// A transport error can have no message, or put it below a stack of wrappers.
// Only fall back to a plain line if the header itself proves an error.
fn wrapper_only_error(name: &str, text: &str) -> Option<String> {
    let mut lines = text.lines();
    let mut header = lines.next()?.trim();
    loop {
        let rest = header
            .strip_prefix("Error:")
            .or_else(|| header.strip_prefix("Failed:"))
            .or_else(|| header.strip_prefix("[Error]"))?;
        if header.starts_with("[Error]") && !rest.trim().is_empty() {
            return Some(rest.trim().to_string());
        }
        header = tool_receipt(name, rest);
        if header.is_empty() {
            return Some(
                lines
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or("No diagnostic captured")
                    .to_string(),
            );
        }
    }
}

/// A multi-wait returns rows rather than a single Status field. A missing
/// receipt is a warning about verification, not evidence the command ran.
fn background_issue(text: &str) -> Option<String> {
    let text = text
        .strip_prefix("Error:")
        .map_or(text, |body| tool_receipt("bg", body));
    if text.starts_with("Multi-task wait returned: ") {
        let mut total = 0;
        let mut failed = 0;
        for status in text.lines().filter_map(|line| {
            let (_, task) = line.strip_prefix("- ")?.split_once(" · ")?;
            Some(task.rsplit_once(" · ")?.1)
        }) {
            total += 1;
            if status == "failed" {
                failed += 1;
            }
        }
        if failed > 0 {
            return Some(format!("{failed} of {total} background tasks failed"));
        }
    }
    if text.starts_with("Task: ")
        && text
            .lines()
            .take_while(|line| *line != "Output preview:")
            .any(|line| line.starts_with("Status: unknown (no receipt)"))
    {
        return Some("No receipt: verify the outcome before retrying".into());
    }
    None
}

/// The runner reports tool errors explicitly and appends a nonzero exit to
/// failed commands. Without either, inspection tools can quote diagnostics
/// verbatim without failing themselves. Keep input values out of the reason.
pub fn failure_reason_for_call(
    name: &str,
    input: &serde_json::Value,
    content: &str,
) -> Option<String> {
    let content = tool_receipt(name, content);
    let name = jcode_tool_types::resolve_tool_name(name);
    if name == "bg"
        && let Some(issue) = background_issue(content)
    {
        return Some(issue);
    }
    let shell_exit = (name == "bash").then(|| final_exit(content)).flatten();
    if shell_exit == Some(0) {
        return None;
    }
    let failure = parse_tool_failure(content);
    let command = input.get("command").and_then(|v| v.as_str());
    // A quoted, unfinished file diff can hide the real footer from the
    // diagnostic scan and leave behind an unrelated earlier exit code.
    if let Some(code) = shell_exit
        && failure
            .as_ref()
            .is_none_or(ToolFailureSummary::is_exit_only)
    {
        return Some(
            match command.and_then(|cmd| shell::shell_exit_hint(cmd, code)) {
                Some(hint) => format!("{hint} · exit {code}"),
                None => format!("exit {code}"),
            },
        );
    }
    let Some(failure) = failure else {
        return wrapper_only_error(name, content);
    };
    if let Some(reason) = null_argument_reason(name, input, &failure.reason) {
        return Some(reason);
    }
    // An inspection may print an old exit followed by more log entries.
    // A real shell failure has its own terminal footer, not just an inner code.
    if shell_exit.is_none() {
        let explicit = [
            "Error:",
            "[Error]",
            "Failed:",
            "[Skipped",
            "[Tool '",
            "Tool output missing",
            "[stderr]",
            "✗",
        ]
        .iter()
        .any(|prefix| content.starts_with(prefix));
        if !explicit
            && (matches!(
                name,
                "read" | "agentgrep" | "session_search" | "conversation_search"
            ) || name == "bash" && command.is_some_and(shell::prints_data))
        {
            return None;
        }
    }
    Some(failure.reason)
}

pub fn tool_output_looks_failed(content: &str) -> bool {
    parse_tool_failure(content).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_edit_tool_names() {
        assert_eq!(canonical_tool_name("ApplyPatch"), "apply_patch");
        assert!(is_edit_tool_name("MultiEdit"));
        assert!(!is_edit_tool_name("read"));
    }

    #[test]
    fn diagnostics_after_long_plain_output_keep_case_and_unicode() {
        let mut output = "\toutput: File✓  Error✓  failed to open a demo\n".repeat(512);
        assert_eq!(parse_tool_failure(&output), None);
        output.push_str("  [stderr] fAiLeD:  [read]  FaTaL:  accès refusé 界  \n");
        output.push_str("error: weaker trailing error\nExit code: 128\n");
        assert_eq!(
            parse_tool_failure(&output),
            Some(ToolFailureSummary {
                reason: "accès refusé 界".into(),
                exit_code: Some(128),
            })
        );
    }

    #[test]
    fn summarizes_tool_errors() {
        assert_eq!(
            concise_tool_error_summary("Error: missing field `command`").as_deref(),
            Some("missing field `command`")
        );
        assert_eq!(
            concise_tool_error_summary("--- Command finished with exit code: 2 ---").as_deref(),
            Some("exit 2")
        );
    }

    #[test]
    fn structural_failure_regressions() {
        for (input, reason, code) in [
            (
                "Error: [selfdev] Error: source metadata was for /old/path",
                "source metadata was for /old/path",
                None,
            ),
            (
                "Error: error: Error: Unexpected string",
                "Unexpected string",
                None,
            ),
            (
                "[stderr] warning: unused variable\n[stderr] error[E0308]: mismatched types",
                "[E0308]: mismatched types",
                None,
            ),
            (
                "Command exited code101\nError: /src/main.rs: incorrect argument",
                "/src/main.rs: incorrect argument",
                Some(101),
            ),
            (
                "error: could not compile `demo` due to 1 previous error\nerror[E0308]: mismatched types",
                "[E0308]: mismatched types",
                None,
            ),
            ("Error: Command exited with code 101", "exit 101", Some(101)),
            ("Exit code: 2", "exit 2", Some(2)),
            (
                "Error: request failed\nCaused by:\n    0: opening /tmp/data\n    1: permission denied",
                "permission denied",
                None,
            ),
            (
                "thread 'main' panicked at src/main.rs:4:2:\nmissing configuration /etc/demo",
                "src/main.rs:4:2: missing configuration /etc/demo",
                None,
            ),
            (
                "Traceback (most recent call last):\n  File \"main.py\", line 3\nValueError: invalid value",
                "ValueError: invalid value",
                None,
            ),
            (
                "[tool timing: duration=3ms]\nError: [read] Failed: unavailable",
                "unavailable",
                None,
            ),
        ] {
            assert_eq!(
                parse_tool_failure(input),
                Some(ToolFailureSummary {
                    reason: reason.into(),
                    exit_code: code
                }),
                "{input}"
            );
            assert!(tool_output_looks_failed(input));
            assert_eq!(concise_tool_error_summary(input).as_deref(), Some(reason));
        }
    }

    #[test]
    fn preserves_full_diagnostics_and_ignores_success() {
        let reason = format!("/a/long/path: {}", "detail ".repeat(100));
        assert_eq!(
            concise_tool_error_summary(&format!("Error: {reason}")),
            Some(reason.trim_end().into())
        );
        for output in [
            "",
            "Exit code: 0",
            "Command exited code0",
            "[stderr] warning: unused variable",
            "[read] completed successfully",
            "There was an error: in the example",
            "[tool timing: duration=3ms]",
            "Finished successfully\n0 errors, 0 failures",
        ] {
            assert_eq!(parse_tool_failure(output), None, "{output}");
            assert!(!tool_output_looks_failed(output));
        }
    }

    #[test]
    fn preserves_codes_and_normalizes_ansi() {
        for (raw, expected) in [
            (
                "Error: [read] [ENOENT] /tmp/missing",
                "[ENOENT] /tmp/missing",
            ),
            ("[stderr] [EACCES] /private/data", "[EACCES] /private/data"),
            (
                "\u{1b}[31mError:\u{1b}[0m [selfdev] Error: denied",
                "denied",
            ),
            (
                "\u{1b}[1;31merror[E0308]\u{1b}[0m: mismatched types",
                "[E0308]: mismatched types",
            ),
            (
                "Error: expected literal [tool timing: duration=3ms] here",
                "expected literal [tool timing: duration=3ms] here",
            ),
            (
                "Error: expected literal [tool timing: duration=3ms]",
                "expected literal [tool timing: duration=3ms]",
            ),
            (
                "\u{1b}]8;;https://example.invalid\u{1b}\\Error: denied\u{1b}]8;;\u{1b}\\",
                "denied",
            ),
        ] {
            assert_eq!(
                concise_tool_error_summary(raw).as_deref(),
                Some(expected),
                "{raw:?}"
            );
            assert!(tool_output_looks_failed(raw));
        }
        assert!(!tool_output_looks_failed(
            "\u{1b}[32m[stderr] warning: unused\u{1b}[0m"
        ));
    }

    #[test]
    fn panic_notes_and_backtraces_are_not_causes() {
        let header = "thread 'main' panicked at src/main.rs:42:9:";
        for suffix in [
            "note: run with RUST_BACKTRACE=1\nstack backtrace:\n   0: demo::main",
            "stack backtrace:\n   0: demo::main",
        ] {
            assert_eq!(
                concise_tool_error_summary(&format!("{header}\n{suffix}")).as_deref(),
                Some(header)
            );
        }
        assert_eq!(
            concise_tool_error_summary(&format!(
                "{header}\nactual cause\nnote: run with RUST_BACKTRACE=1"
            ))
            .as_deref(),
            Some("src/main.rs:42:9: actual cause")
        );
        let inline = "thread 'main' panicked at src/main.rs:42:9: actual cause";
        assert_eq!(
            concise_tool_error_summary(&format!("{inline}\nnote: run with RUST_BACKTRACE=1"))
                .as_deref(),
            Some(inline)
        );
    }

    #[test]
    fn exit_only_is_canonical_even_with_boilerplate() {
        for raw in [
            "Error: Command exited with code 101",
            "error: could not compile `demo` due to 1 previous error\nExit code: 101",
            "\u{1b}[31mExit code: 101\u{1b}[0m",
        ] {
            assert_eq!(
                parse_tool_failure(raw),
                Some(ToolFailureSummary {
                    reason: "exit 101".into(),
                    exit_code: Some(101)
                })
            );
        }
    }

    #[test]
    fn fatal_diagnostics_outrank_generic_errors() {
        let reason = "loose object abc123 is corrupt";
        for (output, exit_code) in [
            ("fatal: loose object abc123 is corrupt", None),
            (
                "error: object file .git/objects/ab/c123 is empty\nfatal: loose object abc123 is corrupt",
                None,
            ),
            (
                "Error: Command exited with code 128\nerror: object file .git/objects/ab/c123 is empty\n[stderr] fatal: loose object abc123 is corrupt",
                Some(128),
            ),
            (
                "Error: [stderr] FATAL: loose object abc123 is corrupt",
                None,
            ),
        ] {
            assert_eq!(
                parse_tool_failure(output),
                Some(ToolFailureSummary {
                    reason: reason.into(),
                    exit_code
                })
            );
            assert!(tool_output_looks_failed(output));
        }
    }

    #[test]
    fn detects_failed_tool_output() {
        assert!(tool_output_looks_failed("Status: failed"));
        assert!(tool_output_looks_failed("Exit code: 1"));
        assert!(tool_output_looks_failed(
            "✗ demo.txt: failed to find expected lines"
        ));
        assert!(tool_output_looks_failed(
            "[apply_patch] ✗ demo.txt: failed to find expected lines"
        ));
        assert!(!tool_output_looks_failed("Exit code: 0"));
        assert!(!tool_output_looks_failed("completed successfully"));
    }
}
