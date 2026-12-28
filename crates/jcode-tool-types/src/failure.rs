//! Tool-result diagnostics shared by the notification producer and display clients.
//! These are for presentation only, never for deciding whether to retry a tool.

mod build;
mod diagnostics;

pub use diagnostics::final_exit;

/// A compact diagnostic, independent of transport wrappers and UI truncation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolFailureSummary {
    pub reason: String,
    pub exit_code: Option<i32>,
}

impl ToolFailureSummary {
    pub fn is_exit_only(&self) -> bool {
        self.exit_code
            .is_some_and(|code| self.reason == format!("exit {code}"))
    }
}

// An unparseable marker in printed output is not evidence of a process exit.
fn parse_status(number: &str) -> Option<i32> {
    let Ok(code) = number.parse() else {
        return None;
    };
    Some(code)
}

fn exit_code(line: &str) -> Option<i32> {
    let lower = line.to_ascii_lowercase();
    let rest = [
        "exit status:",
        "exit code:",
        "exit code ",
        "exited with code ",
        "exited code ",
        "exited code",
    ]
    .iter()
    .find_map(|marker| lower.find(marker).map(|at| &line[at + marker.len()..]))?;
    let number = rest
        .trim_start()
        .split(|c: char| !c.is_ascii_digit() && c != '-')
        .next()?;
    parse_status(number)
}

/// The caller trims the line once. Removing a wrapper can introduce only
/// leading whitespace, not trailing whitespace.
fn strip_wrappers(mut line: &str) -> (&str, u8) {
    let mut severity = 0;
    loop {
        if let Some((_, rest)) = line
            .strip_prefix("[tool timing:")
            .and_then(|s| s.split_once(']'))
        {
            line = rest.trim_start();
            continue;
        }
        if matches!(line.as_bytes().first(), Some(b'e' | b'E' | b'f' | b'F'))
            && let Some(prefix) = ["error:", "failed:", "fatal:"].iter().find(|prefix| {
                line.get(..prefix.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
            })
            && !line[prefix.len()..].starts_with(':')
        {
            line = line[prefix.len()..].trim_start();
            severity = severity.max(if *prefix == "fatal:" { 65 } else { 50 });
            continue;
        }
        if let Some(rest) = line.strip_prefix('✗') {
            line = rest.trim_start();
            severity = severity.max(50);
            continue;
        }
        if let Some(rest) = line.strip_prefix('[')
            && let Some((tag, tail)) = rest.split_once(']')
            && !tag.is_empty()
            && tag.chars().all(|c| c.is_ascii_alphanumeric() || "_-./".contains(c))
            // Uppercase errno and compiler codes are content, not transport labels.
            && !tag.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            line = tail.trim_start();
            continue;
        }
        return (line, severity);
    }
}

/// Remove terminal escape sequences before captured command output is rendered.
///
/// Captured output is not attached to a terminal, so retaining control sequences
/// cannot provide useful styling. It can, however, leak SGR parameters as visible
/// text or allow OSC and other terminal commands to reach the renderer.
pub fn strip_ansi_escape_sequences(text: &str) -> String {
    fn consume_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
        for ch in chars.by_ref() {
            if ('@'..='~').contains(&ch) {
                break;
            }
        }
    }

    fn consume_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
        let mut saw_escape = false;
        for ch in chars.by_ref() {
            if ch == '\u{7}' || (saw_escape && ch == '\\') {
                break;
            }
            saw_escape = ch == '\u{1b}';
        }
    }

    fn consume_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                consume_csi(chars);
            }
            Some(']' | 'P' | 'X' | '^' | '_') => {
                chars.next();
                consume_string(chars);
            }
            Some(_) => {
                while chars
                    .peek()
                    .is_some_and(|ch| ('\u{20}'..='\u{2f}').contains(ch))
                {
                    chars.next();
                }
                if chars
                    .peek()
                    .is_some_and(|ch| ('\u{30}'..='\u{7e}').contains(ch))
                {
                    chars.next();
                }
            }
            None => {}
        }
    }

    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => consume_escape(&mut chars),
            '\u{9b}' => consume_csi(&mut chars),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => consume_string(&mut chars),
            '\u{80}'..='\u{9f}' => {}
            _ => clean.push(ch),
        }
    }
    clean
}

/// Extract the strongest diagnostic across the entire output, without modifying
/// raw output or applying display-width limits. Wrappers and exit summaries are
/// weaker evidence than diagnostics and explicit cause chains.
pub fn parse_tool_failure(content: &str) -> Option<ToolFailureSummary> {
    parse_failure(content, false)
}

/// A failed task notification already proves failure. Its preview may contain
/// just a shell diagnostic, with no severity marker or exit code of its own.
pub fn parse_known_tool_failure(content: &str) -> Option<ToolFailureSummary> {
    parse_failure(content, true)
}

fn parse_failure(content: &str, known_failed: bool) -> Option<ToolFailureSummary> {
    let mut best: Option<(u8, String)> = None;
    let mut code = None;
    let mut cause_chain = false;
    let mut panic_location = None;
    // Most results are plain text. Only decode and copy a whole tool output
    // if it actually contains an escape sequence.
    let stripped = content
        .contains([
            '\x1b', '\u{9b}', '\u{9d}', '\u{90}', '\u{98}', '\u{9e}', '\u{9f}',
        ])
        .then(|| strip_ansi_escape_sequences(content));
    let receipt = diagnostics::without_file_diff(stripped.as_deref().unwrap_or(content));
    let content = without_timing(&receipt);
    let first = content.lines().next()?;
    let (header, _) = strip_wrappers(first);
    if !known_failed && diagnostics::is_success_receipt(content) {
        return None;
    }
    if diagnostics::interrupted(header) || header.starts_with("Await incomplete.") {
        return Some(ToolFailureSummary {
            reason: header.trim_matches(['[', ']']).to_string(),
            exit_code: None,
        });
    }
    // `bg output` and `bg tail` put the result in a single bracketed line.
    if header.starts_with("[task ") && header.contains(" · status: failed") {
        code = header
            .split_once(" · exit: ")
            .and_then(|(_, value)| parse_status(value.split([' ', ']']).next()?))
            .filter(|&n| n != 0);
        let detail = header
            .split_once(" · error: ")
            .map(|(_, e)| e.trim_end_matches(']'));
        best = Some(match detail {
            Some(reason) if !reason.starts_with("Command exited with code ") => {
                (50, reason.to_string())
            }
            _ => (10, "Background task failed".to_string()),
        });
    }
    let mut lines = content.lines();
    while let Some(raw) = lines.next() {
        let (mut line, marked) = strip_wrappers(raw.trim());
        if line.is_empty() {
            continue;
        }
        if marked > 0 && diagnostics::is_source_fragment(line) {
            continue;
        }
        if marked > 0
            && let Some(detail) = diagnostics::wrapper_detail(line, lines.clone())
        {
            if best.as_ref().is_none_or(|(previous, _)| *previous < 50) {
                best = Some((50, detail));
            }
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let is_exit = lower.starts_with("exit code:")
            || lower.starts_with("--- command finished with exit code:")
            || lower.starts_with("command exited")
            || lower.starts_with("process exited")
            || lower.starts_with("process didn't exit successfully");
        if is_exit
            && let Some(value) = exit_code(line)
            && value != 0
        {
            code = Some(value);
        }
        let mut score = marked;
        if let Some((tag, _)) = line.strip_prefix('[').and_then(|rest| rest.split_once(']'))
            && tag.starts_with('E')
            && tag.len() > 1
            && tag
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            score = 80;
        }
        if lower.starts_with("error[e") && line.contains("]:") {
            line = &line[5..];
            score = 80;
        }
        if lower.starts_with("caused by:") {
            cause_chain = true;
            line = line[10..].trim();
            score = 70;
        } else if cause_chain && raw.starts_with(char::is_whitespace) {
            if let Some((index, rest)) = line.split_once(':')
                && index.chars().all(|c| c.is_ascii_digit())
            {
                line = rest.trim();
            }
            score = 70;
        } else {
            cause_chain = false;
        }
        let mut detail_reason = None;
        if lower.starts_with("thread '") && lower.contains("panicked at") {
            panic_location = line
                .split_once("panicked at ")
                .and_then(|(_, location)| location.strip_suffix(':'));
            score = 60;
        } else if let Some(location) = panic_location.take()
            && !lower.starts_with("note:")
            && !lower.starts_with("stack backtrace:")
            && !lower.starts_with("backtrace:")
            && !diagnostics::is_test_boilerplate(&lower)
            && !is_exit
            && !line.starts_with(|c: char| c.is_ascii_digit())
        {
            detail_reason = Some(format!("{location}: {line}"));
            score = 85;
        }
        if let Some((kind, detail)) = line.split_once(':')
            && (kind.ends_with("Error") || kind.ends_with("Exception"))
            && !detail.starts_with(':')
            && !diagnostics::is_source_fragment(detail.trim())
            && kind
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
        {
            // A subprocess exception repeats the command and exit code.
            // Keep the child's actual error, even if it came earlier.
            if kind == "subprocess.CalledProcessError"
                && let Some((_, status)) = detail.rsplit_once(" returned non-zero exit status ")
                && let Ok(status) = status.trim_end_matches('.').parse::<i32>()
            {
                detail_reason = Some(format!("subprocess exited with status {status}"));
                score = 30;
            } else {
                score = 80;
            }
        }
        if lower.starts_with("compile terminated by signal")
            || lower.contains(": compile terminated by signal")
        {
            score = 60;
        }
        if lower == "status: failed" {
            score = 10;
        } else if marked > 0
            && lower.starts_with("linking with ")
            && lower.contains("failed: exit status:")
        {
            score = 30;
        } else if lower == "failed to start"
            || lower == "terminated"
            || (marked > 0 && diagnostics::is_generic(&lower))
        {
            score = 20;
        }
        if is_exit
            || lower.starts_with("could not compile ")
            || lower.starts_with("aborting due to ")
        {
            score = if marked > 0 && !(is_exit && code.is_some()) {
                10
            } else {
                0
            };
        }
        if score > 0
            && best.as_ref().is_none_or(|(previous, _)| {
                score > *previous || (cause_chain && score == *previous)
            })
        {
            let (reason, _) = strip_wrappers(line);
            if !reason.is_empty() {
                best = Some((score, detail_reason.unwrap_or_else(|| reason.to_string())));
            }
        }
    }
    // Unmarked stderr and compiler output are useful *reasons*, not evidence
    // that a read, search or a successful command itself failed.
    if !known_failed && best.is_none() && code.is_none() {
        return None;
    }
    let reason = best
        .as_ref()
        .is_none_or(|(score, _)| *score < 50)
        .then(|| diagnostics::specific_cause(content))
        .flatten()
        .or_else(|| {
            best.filter(|(score, _)| *score > 10 || code.is_none())
                .map(|(_, reason)| reason)
        })
        .or_else(|| code.map(|code| format!("exit {code}")))?;
    Some(ToolFailureSummary {
        reason,
        exit_code: code,
    })
}

/// The timing prefix can share the first receipt line or occupy its own line.
pub fn without_timing(content: &str) -> &str {
    let text = content.trim_start();
    text.strip_prefix("[tool timing:")
        .and_then(|s| s.split_once(']'))
        .map_or(text, |(_, rest)| rest.trim_start())
}
