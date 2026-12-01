//! Purpose: suggest help, presentation and provider-setting arguments.
//! Invariants: Suggestions are inert and legacy branch precedence remains unchanged.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_presentation.rs
//! ├── crates/jcode-tui-style/src/lib.rs
//! ├── crates/jcode-tui/src/tui/app.rs
//! ├── crates/jcode-tui/src/tui/app/completion_candidates.rs
//! └── crates/jcode-tui/src/tui/app/helpers.rs
//! Inbound consuming file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_presentation.rs
//! └── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs
use crate::tui::app::{App, helpers::effort_display_label};
impl App {
    pub(super) fn presentation_argument_suggestions(
        &self,
        input: &str,
        prefix: &str,
    ) -> Option<Vec<(String, &'static str)>> {
        let trimmed = prefix.trim_end();
        if prefix.starts_with("/help ") || prefix.starts_with("/? ") {
            let base = if prefix.starts_with("/? ") {
                "/?"
            } else {
                "/help"
            };
            return Some(
                self.rank_suggestions(
                    input,
                    self.command_candidates()
                        .into_iter()
                        .map(|(cmd, help)| {
                            (format!("{} {}", base, cmd.trim_start_matches('/')), help)
                        })
                        .collect(),
                ),
            );
        }
        if prefix.starts_with("/colors ") || prefix.starts_with("/color ") {
            let base = if prefix.starts_with("/color ") {
                "/color"
            } else {
                "/colors"
            };
            let mut suggestions = vec![
                (
                    format!("{base} harmony"),
                    "Score the palette and list fixes",
                ),
                (
                    format!("{base} generate #8ab4f8"),
                    "Build a harmonious palette from one seed color",
                ),
                (format!("{base} reset"), "Reset every color to its default"),
                (format!("{base} export"), "Print the palette as config TOML"),
            ];
            suggestions.extend(
                jcode_tui_style::ALL_ROLES
                    .iter()
                    .map(|role| (format!("{base} {} #", role.key()), "Set this color role")),
            );
            return Some(self.rank_suggestions(input, suggestions));
        }
        if prefix.starts_with("/git ") || trimmed == "/git" {
            let candidates = vec![("/git status".into(), "Show branch and working tree status")];
            return Some(if prefix.starts_with("/git ") {
                self.rank_suggestions(input, candidates)
            } else {
                candidates
            });
        }
        if prefix.starts_with("/transcript ") || trimmed == "/transcript" {
            let candidates = vec![(
                "/transcript path".into(),
                "Print transcript path without opening",
            )];
            return Some(if prefix.starts_with("/transcript ") {
                self.rank_suggestions(input, candidates)
            } else {
                candidates
            });
        }
        let candidates = if prefix.starts_with("/effort ") {
            [
                "none", "minimal", "low", "medium", "high", "xhigh", "max", "swarm",
            ]
            .iter()
            .map(|e| (format!("/effort {}", e), effort_display_label(e)))
            .collect()
        } else if prefix.starts_with("/fast ") {
            [
                "on",
                "off",
                "status",
                "default on",
                "default off",
                "default status",
            ]
            .iter()
            .map(|m| (format!("/fast {}", m), *m))
            .collect()
        } else if prefix.starts_with("/transport ") {
            ["auto", "https", "websocket"]
                .iter()
                .map(|t| (format!("/transport {}", t), *t))
                .collect()
        } else if prefix.starts_with("/compact ") {
            vec![
                ("/compact mode".into(), "Show/change compaction mode"),
                (
                    "/compact mode status".into(),
                    "Show the current compaction mode",
                ),
                ("/compact mode reactive".into(), "Use reactive compaction"),
                ("/compact mode proactive".into(), "Use proactive compaction"),
                ("/compact mode semantic".into(), "Use semantic compaction"),
            ]
        } else if prefix.starts_with("/compact mode ") {
            // Retained after broad compact branch to preserve current behavior.
            let mut suggestions = vec![(
                "/compact mode status".into(),
                "Show the current compaction mode",
            )];
            suggestions.extend(
                ["reactive", "proactive", "semantic"]
                    .iter()
                    .map(|mode| (format!("/compact mode {}", mode), *mode)),
            );
            suggestions
        } else if prefix.starts_with("/cache ") {
            vec![
                ("/cache stats".into(), "Show KV cache stats"),
                ("/cache status".into(), "Alias for /cache stats"),
                ("/cache extend".into(), "Save 1 hour Anthropic cache TTL"),
                ("/cache 1h".into(), "Save 1 hour Anthropic cache TTL"),
                ("/cache 5m".into(), "Save 5 minute Anthropic cache TTL"),
            ]
        } else {
            return None;
        };
        Some(self.rank_suggestions(input, candidates))
    }
}
