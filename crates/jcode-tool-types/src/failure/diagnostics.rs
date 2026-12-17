//! Distinguish a tool's result from the data it printed. In particular, an
//! unmarked diagnostic is useful only *after* we know the tool failed.

use super::strip_wrappers;

fn starts_with_any(text: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| text.starts_with(prefix))
}

/// A program can print an entire failed run. Only the last runner footer
/// (possibly inside a `bg wait` output fence) settles the shell outcome.
pub(crate) fn final_exit(content: &str) -> Option<i32> {
    let mut lines = content
        .lines()
        .rev()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut last = lines.next()?;
    if last == "```" {
        last = lines.next()?;
    }
    if last.starts_with("Note: this command edits files in place.") {
        last = lines.next()?;
    }
    let number = last
        .strip_prefix("--- Command finished with exit code: ")
        .and_then(|s| s.strip_suffix(" ---"))
        .or_else(|| last.strip_prefix("Exit code: "))?;
    super::parse_status(number)
}

/// File-edit tools append a unified diff to the receipt. Context lines are
/// source, not diagnostics, even if they start with an actual error message.
pub(super) fn without_file_diff(content: &str) -> std::borrow::Cow<'_, str> {
    let Some((receipt, diff)) = content.split_once("\n\nFile diff:\n```diff\n") else {
        return content.into();
    };
    match diff.split_once("\n```") {
        Some((_, rest)) if !rest.trim().is_empty() => format!("{receipt}\n{rest}").into(),
        _ => receipt.into(),
    }
}

/// A status inquiry may include a *different* command's output. Use the
/// status before the output fence, not whatever that command happened to log.
pub(super) fn is_success_receipt(text: &str) -> bool {
    // An adopted worker may complete successfully with an *inner* failed
    // shell result. Preserve its nonzero exit and diagnostic.
    let exit = final_exit(text);
    if exit.is_some_and(|n| n != 0) {
        return false;
    }
    if starts_with_any(
        text,
        &[
            "Await satisfied.",
            "All members done.",
            "Direct message sent to ",
            "Conversation context for ",
            "## Found ",
            "## Turns ",
            "## Search Results for ",
            "Fetched http://",
            "Fetched https://",
        ],
    ) {
        return true;
    }
    if text.starts_with("[task ") {
        let header = text.lines().next().unwrap_or(text);
        return header.contains(" · status: completed") && !header.contains(" · error: ");
    }
    if starts_with_any(
        text,
        &["Task: ", "Background task ", "No terminal event before "],
    ) {
        let header = text
            .split_once("\nOutput preview:")
            .map_or(text, |(header, _)| header);
        let mut statuses = header
            .lines()
            .filter_map(|l| l.strip_prefix("Status: "))
            .peekable();
        if statuses.peek().is_some() {
            return statuses.all(|s| matches!(s, "completed" | "running"));
        }
    }
    exit == Some(0) && !text.contains("Status: failed")
}

pub(super) fn interrupted(text: &str) -> bool {
    matches!(
        text,
        "[Skipped - server reloading]"
            | "[Skipped: user interrupted]"
            | "Tool output missing (session interrupted before tool execution completed)"
    ) || text.starts_with("[Tool '")
        && text.contains("' interrupted by server reload after ")
        && text.ends_with("s]")
}

/// `error: Option<String>,`, `failed: false,`, `SomeError::new(...)`, etc.
/// Don't reject real sentences merely because they mention a type or end in
/// punctuation (for example, a compiler's `expected ...` diagnostic).
pub(super) fn is_source_fragment(value: &str) -> bool {
    matches!(
        value,
        "None" | "Some(" | "null" | "true" | "false" | "0" | "\"\"" | "''"
    ) || value.starts_with("Option<") && value.ends_with('>')
        || value.starts_with("::")
        || value.contains(" => ") && value.ends_with([',', '{'])
        || (value.ends_with([',', ';', '{', '('])
            && (!value.contains(' ')
                || value.starts_with(['&', '{'])
                || value
                    .split_whitespace()
                    .next()
                    .is_some_and(|s| s.contains(['(', '<']))))
}

pub(super) fn is_test_boilerplate(lower: &str) -> bool {
    lower == "failures:"
        || lower.starts_with("test result:")
        || lower.starts_with("test failed")
        || lower.starts_with("justrust: failed")
        || lower.starts_with("test ") && lower.contains(" ... failed")
}

pub(super) fn is_generic(lower: &str) -> bool {
    is_test_boilerplate(lower)
        || lower.starts_with("failed to push some refs")
        || lower.starts_with("no changes written to ")
        || lower.starts_with("edit: no changes written to ")
        || lower.ends_with("regex parse error:")
        || matches!(
            lower,
            "failed" | "command failed" | "build failed" | "tool call failed"
        )
}

/// These tool wrappers have a documented payload on the next nonblank line.
/// Never fall through to arbitrary stdout, e.g. the command itself or a diff.
pub(super) fn wrapper_detail(line: &str, mut rest: std::str::Lines<'_>) -> Option<String> {
    if let Some(cause) = super::build::remote_cause(line) {
        return Some(cause);
    }
    let message = line.strip_prefix("bash: ").unwrap_or(line);
    if message.starts_with("This command was not run.")
        || message.starts_with("This command is blocked and cannot be confirmed.")
    {
        let finding = rest
            .find(|s| !s.trim().is_empty())?
            .trim()
            .strip_prefix("- ")?;
        return Some(format!("Blocked: {finding}"));
    }
    if matches!(line, "|-" | "|" | ">-" | ">") {
        // TAP/YAML multiline error value.
        let next = rest.next()?;
        if next.starts_with(char::is_whitespace) && !next.trim().is_empty() {
            return Some(next.trim().to_string());
        }
    }
    if let Some(detail) = line.strip_suffix(". Either:")
        && detail.contains("old_string found ")
    {
        return Some(detail.to_string());
    }
    // Patch failures often print the same long path both before and after
    // the reason, leaving no room for the reason itself at terminal widths.
    if let Some((file, _)) = line.split_once(": Failed to find expected lines in ") {
        return Some(format!("Failed to find expected lines in {file}"));
    }
    None
}

/// Seek corroborating evidence only for a failed result without a good reason.
/// These patterns also occur in successful searches, help text, and test logs.
pub(super) fn specific_cause(content: &str) -> Option<String> {
    let mut fallback = None;
    let mut build = super::build::BuildTail::default();
    let mut traceback = false;
    let mut frame = None;
    for raw in content.lines() {
        let (line, _) = strip_wrappers(raw.trim());
        if line.is_empty()
            || starts_with_any(line, &["warning:", "note:", "help:", "hint:"])
            || line
                .split_once(": ")
                .is_some_and(|(_, detail)| is_source_fragment(detail))
        {
            continue;
        }
        build.observe(line);
        if let Some(cause) = super::build::remote_cause(line) {
            return Some(cause);
        }
        if line.starts_with("Traceback (most recent call last)") {
            traceback = true;
        } else if traceback && line.starts_with("subprocess.CalledProcessError:") {
            // The Python frame that launched the command is not the cause.
            frame = None;
            traceback = false;
        } else if traceback && line.starts_with("File \"") && line.contains(", line ") {
            frame = Some(line);
        } else if traceback
            && (line.ends_with("Error") || line.ends_with("Exception"))
            && !line.contains(char::is_whitespace)
        {
            return Some(match frame {
                Some(frame) => format!("{line}: {frame}"),
                None => line.to_string(),
            });
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("--- command timed out after ") {
            return Some(line.trim_matches('-').trim().to_string());
        }
        if matches!(
            lower.as_str(),
            "cancelled by user" | "interrupted" | "killed" | "segmentation fault"
        ) || starts_with_any(
            &lower,
            &[
                "command timed out after ",
                "interrupted by server reload",
                "task orphaned:",
                "tool outcome unknown:",
                "hosted turn outcome unknown:",
                "source tree drift detected",
                "source metadata ",
                "! [rejected]",
                "! [remote rejected]",
                "conflict (",
                "assertion failed:",
                "assertionerror",
                "fatal runtime error:",
                "error connecting to ",
                "error writing files:",
                "missing required ",
                "justrust: remote build failed:",
                "justrust: remote required,",
                "justrust: could not ",
                "dev_cargo: explicit cargo test filter matched zero tests",
                "✘ [error]",
                "[error]",
            ],
        ) || lower.contains(": source tree drift detected")
            || lower.contains(": source metadata ")
            || lower.starts_with("npm error ") && !lower.contains("complete log")
        {
            return Some(line.to_string());
        }
        // Compiler/checker output: file:line[:column]: error[...]: ... .
        if let Some((location, detail)) = line.split_once(": ")
            && location
                .rsplit_once(':')
                .is_some_and(|(_, n)| n.parse::<usize>().is_ok())
            && starts_with_any(
                detail,
                &[
                    "error:",
                    "error(",
                    "error[",
                    "error ",
                    "fatal error:",
                    "trailing whitespace.",
                    "new blank line at EOF.",
                ],
            )
        {
            return Some(line.to_string());
        }
        let line = line.strip_prefix("= note: ").unwrap_or(line);
        if let Some((program, detail)) = line.split_once(": ")
            && !program.contains(char::is_whitespace)
            && !starts_with_any(detail, &["warning:", "note:"])
            && (matches!(
                program,
                "bash"
                    | "sh"
                    | "zsh"
                    | "rg"
                    | "grep"
                    | "sed"
                    | "awk"
                    | "ls"
                    | "cat"
                    | "head"
                    | "tail"
                    | "find"
                    | "cp"
                    | "mv"
                    | "mkdir"
                    | "rm"
                    | "chmod"
                    | "ssh"
                    | "scp"
                    | "curl"
                    | "jq"
                    | "sudo"
                    | "timeout"
                    | "rust-lld"
                    | "ld.lld"
                    | "ld"
                    | "mold"
            ) || starts_with_any(
                detail,
                &[
                    "[ERROR]",
                    "error: ",
                    "can't open ",
                    "cannot ",
                    "unrecognized ",
                    "invalid ",
                    "unknown option",
                ],
            ) || detail.contains(": unsupported: ")
                || detail.contains(": InvalidMetadata: "))
        {
            if let Some((_, cause)) = line.split_once(": IO error for operation on ") {
                return Some(format!("{program}: {cause}"));
            }
            return Some(line.to_string());
        }
        if lower.split(": ").any(|part| {
            starts_with_any(
                part,
                &[
                    "no such file or directory",
                    "permission denied",
                    "operation not permitted",
                    "command not found",
                    "connection refused",
                    "connection reset by peer",
                    "connection timed out",
                    "host key verification failed",
                    "no space left on device",
                    "read-only file system",
                    "broken pipe",
                ],
            )
        }) {
            return Some(line.to_string());
        }
        if lower.starts_with("test ") && lower.contains(" ... failed") {
            return Some(line.to_string());
        }
        if lower.starts_with("not ok ")
            || lower.starts_with("failed ")
            || lower.starts_with("test result: failed")
            || lower.starts_with("usage: ")
            || lower.starts_with("justrust: local ")
            || lower.starts_with("justrust: failed ")
            || lower.starts_with("which: no ")
            || lower.starts_with("nothing to commit")
            || lower.starts_with("no changes added to commit")
        {
            fallback.get_or_insert(line);
        }
    }
    build
        .reason()
        .or_else(|| fallback.map(str::to_string))
        .or_else(|| frame.map(|f| format!("Traceback: {f}")))
}
