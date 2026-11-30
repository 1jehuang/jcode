//! Purpose: retain TUI embedded-command recognition and completion compatibility.
//! Invariants: The adapter preserves legacy scanning and does not enable leading-only parsing.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/slash_command_parser.rs
//! └── crates/jcode-protocol/src/command/legacy.rs
//! Inbound consuming file tree:
//! crates/jcode-tui/src/tui/app/slash_command_parser.rs
//! ├── crates/jcode-tui/src/tui/app/completion_autocomplete.rs
//! └── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs

pub(super) use crate::protocol::command::legacy::{
    SlashCommandMatch, active_token_before_cursor, find_known_commands,
};

#[cfg(test)]
mod tests {
    use super::*;
    const COMMANDS: &[&str] = &["/plan", "/review", "/help"];
    #[test]
    fn finds_known_commands_at_start_and_after_whitespace() {
        assert_eq!(
            find_known_commands("test /plan now /review", COMMANDS),
            vec![
                SlashCommandMatch {
                    start: 5,
                    name_end: 10
                },
                SlashCommandMatch {
                    start: 15,
                    name_end: 22
                },
            ]
        );
    }
    #[test]
    fn ignores_urls_paths_unknown_commands_and_code() {
        assert!(find_known_commands("https://example.com /tmp /unknown", COMMANDS).is_empty());
        assert!(find_known_commands("`/plan` ```\n/review\n```", COMMANDS).is_empty());
    }
    #[test]
    fn finds_active_partial_token_for_completion() {
        assert_eq!(active_token_before_cursor("text /pla", 9), Some((5, 9)));
        assert_eq!(active_token_before_cursor("https://pla", 11), None);
    }
}
