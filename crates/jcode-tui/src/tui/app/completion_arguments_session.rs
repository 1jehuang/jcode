//! Purpose: offer session and workflow argument completions without executing work.
//! Invariants: Invalid numeric rewind targets return an empty claimed result.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_session.rs
//! ├── crates/jcode-base/src/goal.rs
//! ├── crates/jcode-tui/src/tui/app.rs
//! ├── crates/jcode-tui/src/tui/app/completion_candidates.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_session.rs
//! └── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs
use crate::tui::app::App;
impl App {
    pub(super) fn session_argument_suggestions(
        &self,
        input: &str,
        prefix: &str,
    ) -> Option<Vec<(String, &'static str)>> {
        if prefix.starts_with("/goals show ") {
            let relevant_goals = crate::goal::list_relevant_goals(
                self.session
                    .working_dir
                    .as_deref()
                    .map(std::path::Path::new),
            )
            .unwrap_or_default();
            return Some(
                self.rank_suggestions(
                    input,
                    relevant_goals
                        .into_iter()
                        .map(|goal| (format!("/goals show {}", goal.id), "Open this goal"))
                        .collect(),
                ),
            );
        }
        if prefix.starts_with("/goals ") {
            return Some(self.rank_suggestions(
                input,
                vec![
                    ("/goals resume".into(), "Resume the current goal"),
                    ("/goals show".into(), "Open a specific goal by id"),
                ],
            ));
        }
        if prefix.starts_with("/selfdev ") {
            return Some(self.rank_suggestions(
                input,
                vec![
                    (
                        "/selfdev status".into(),
                        "Show current self-dev/build status",
                    ),
                    ("/selfdev enter".into(), "Open a blank self-dev session"),
                    (
                        "/selfdev enter ".into(),
                        "Open a self-dev session with a prompt",
                    ),
                ],
            ));
        }
        if prefix.starts_with("/rewind ") {
            let arg = prefix.strip_prefix("/rewind ").unwrap_or_default().trim();
            let visible_count = self.session.rewind_target_count();
            if !arg.is_empty() && arg.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(n) = arg.parse::<usize>()
                    && (1..=visible_count).contains(&n)
                {
                    return Some(vec![(format!("/rewind {}", n), "Rewind to this message")]);
                }
                return Some(Vec::new());
            }
            return Some(
                self.rank_suggestions(
                    input,
                    (1..=visible_count)
                        .map(|n| (format!("/rewind {}", n), "Rewind to this message"))
                        .collect(),
                ),
            );
        }
        None
    }
}
