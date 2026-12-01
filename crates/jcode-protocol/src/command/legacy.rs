//! Purpose: preserve the TUI's existing embedded-command and completion scanner.
//! Invariants: Existing TUI token boundaries and byte spans remain exact.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/command/legacy.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/command/legacy.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── crates/jcode-protocol/src/command/tests.rs
//! └── crates/jcode-tui/src/tui/app/slash_command_parser.rs

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlashCommandMatch {
    pub start: usize,
    pub name_end: usize,
}
pub fn find_known_commands(input: &str, names: &[&str]) -> Vec<SlashCommandMatch> {
    let mut matches = Vec::new();
    scan_slash_tokens(input, |start, end| {
        if names.contains(&&input[start..end]) {
            matches.push(SlashCommandMatch {
                start,
                name_end: end,
            });
        }
    });
    matches
}
pub fn active_token_before_cursor(input: &str, cursor: usize) -> Option<(usize, usize)> {
    let cursor = cursor.min(input.len());
    if !input.is_char_boundary(cursor) {
        return None;
    }
    let mut active = None;
    scan_slash_tokens(&input[..cursor], |start, end| {
        if end == cursor {
            active = Some((start, end));
        }
    });
    active
}
fn scan_slash_tokens(input: &str, mut on_token: impl FnMut(usize, usize)) {
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut in_backticks = false;
    let mut in_fenced_code = false;
    let mut escaped = false;
    let mut line_start = true;
    let mut iter = input.char_indices().peekable();
    while let Some((index, ch)) = iter.next() {
        if in_fenced_code {
            if line_start && ch == '`' && input[index..].starts_with("```") {
                iter.next();
                iter.next();
                in_fenced_code = false;
                line_start = false;
                continue;
            }
            line_start = ch == '\n';
            continue;
        }
        if escaped {
            escaped = false;
            line_start = ch == '\n';
            continue;
        }
        if ch == '\\' {
            escaped = true;
            line_start = false;
            continue;
        }
        if !in_single_quote && !in_double_quote && ch == '`' {
            if line_start && input[index..].starts_with("```") {
                iter.next();
                iter.next();
                in_fenced_code = true;
                line_start = false;
                continue;
            }
            in_backticks = !in_backticks;
            line_start = false;
            continue;
        }
        if in_backticks {
            line_start = ch == '\n';
            continue;
        }
        if !in_double_quote && ch == '\'' {
            in_single_quote = !in_single_quote;
            line_start = false;
            continue;
        }
        if !in_single_quote && ch == '"' {
            in_double_quote = !in_double_quote;
            line_start = false;
            continue;
        }
        if !in_single_quote
            && !in_double_quote
            && ch == '/'
            && (index == 0
                || input[..index]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace))
        {
            let end = input[index..]
                .char_indices()
                .find_map(|(offset, value)| value.is_whitespace().then_some(index + offset))
                .unwrap_or(input.len());
            on_token(index, end);
            line_start = false;
            continue;
        }
        line_start = ch == '\n';
    }
}
