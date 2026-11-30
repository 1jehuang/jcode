//! Purpose: suggest connection and usage commands without adding user consent.
//! Invariants: Cloud replacement consent requires an explicit yes prefix; reset review ranks first.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_connection.rs
//! ├── crates/jcode-tui/src/tui/app.rs
//! └── crates/jcode-tui/src/tui/app/completion_candidates.rs
//! Inbound consuming file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_connection.rs
//! └── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs
use crate::tui::app::App;

impl App {
    pub(super) fn connection_argument_suggestions(
        &self,
        input: &str,
        prefix: &str,
    ) -> Option<Vec<(String, &'static str)>> {
        if prefix.starts_with("/cloud ") {
            let mut candidates = vec![
                (
                    "/cloud --dry-run".into(),
                    "Preview moving this session and its swarm",
                ),
                (
                    "/cloud replace".into(),
                    "Show safe repository replacement commands",
                ),
                (
                    "/cloud replace --dry-run".into(),
                    "Preview replacing cloud code with local files",
                ),
                ("/cloud status".into(), "Show session location"),
                (
                    "/cloud reload".into(),
                    "Restart the cloud daemon onto its new runtime once idle",
                ),
                ("/cloud cancel".into(), "Cancel a pending cloud command"),
            ];
            if prefix.starts_with("/cloud replace --y") {
                candidates.push((
                    "/cloud replace --yes".into(),
                    "Replace cloud code, preserving the old checkout in a backup",
                ));
            }
            return Some(self.rank_suggestions(input.trim_end(), candidates));
        }
        if prefix.starts_with("/usage ") {
            return Some(self.rank_suggestions(
                input.trim_end(),
                vec![
                    ("/usage claude".into(), "Show Claude usage only"),
                    ("/usage openai".into(), "Show OpenAI (ChatGPT) usage only"),
                    ("/usage copilot".into(), "Show GitHub Copilot usage only"),
                    ("/usage cursor".into(), "Show Cursor usage only"),
                    ("/usage gemini".into(), "Show Google Gemini usage only"),
                    ("/usage antigravity".into(), "Show Antigravity usage only"),
                    ("/usage openrouter".into(), "Show OpenRouter usage only"),
                ],
            ));
        }
        if prefix.starts_with("/reset ") {
            return Some(self.rank_suggestions(
                input.trim_end(),
                vec![
                    (
                        "/reset usage limits openai".into(),
                        "Review an available banked reset (read-only)",
                    ),
                    (
                        "/reset usage limits openai confirm".into(),
                        "Spend the pending banked reset",
                    ),
                    (
                        "/reset usage limits openai cancel".into(),
                        "Clear the pending reset confirmation",
                    ),
                    (
                        "/reset usage limits claude".into(),
                        "Review the Claude session-limit reset (read-only)",
                    ),
                    (
                        "/reset usage limits claude confirm".into(),
                        "Spend the pending Claude session-limit reset",
                    ),
                    (
                        "/reset usage limits claude cancel".into(),
                        "Clear the pending Claude reset confirmation",
                    ),
                ],
            ));
        }
        None
    }
}
