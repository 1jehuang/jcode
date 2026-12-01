//! Purpose: suggest model, profile and agent-workflow arguments.
//! Invariants: Bare-command lists retain their original ordering, distinct from ranked prefixes.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_agents.rs
//! ├── crates/jcode-tui/src/tui/app.rs
//! ├── crates/jcode-tui/src/tui/app/completion_candidates.rs
//! └── crates/jcode-tui/src/tui/app/completion_models.rs
//! Inbound consuming file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_agents.rs
//! └── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs
use crate::tui::app::App;
impl App {
    pub(super) fn agent_argument_suggestions(
        &self,
        input: &str,
        prefix: &str,
    ) -> Option<Vec<(String, &'static str)>> {
        let trimmed = prefix.trim_end();
        if prefix.starts_with("/model ") || prefix.starts_with("/models ") {
            if let Some(spec) = input
                .strip_prefix("/model ")
                .or_else(|| input.strip_prefix("/models "))
                && let Some((model, _)) = spec.rsplit_once('@')
            {
                let suggestions = self.model_provider_suggestion_candidates(model);
                if !suggestions.is_empty() {
                    return Some(self.rank_suggestions(input, suggestions));
                }
            }
            let suggestions = self.model_suggestion_candidates();
            return Some(if suggestions.is_empty() {
                vec![("/model".into(), "Open model picker")]
            } else {
                self.rank_suggestions(input, suggestions)
            });
        }
        let candidates = if prefix.starts_with("/agent ") {
            vec![
                ("/agent off".into(), "Clear the selected agent profile"),
                (
                    "/agent reload".into(),
                    "Explicitly reload the selected profile from the server",
                ),
            ]
        } else if prefix.starts_with("/agents ") {
            vec![
                ("/agents swarm".into(), "Configure swarm/subagent model"),
                ("/agents review".into(), "Configure code review model"),
                ("/agents judge".into(), "Configure judge model"),
                (
                    "/agents memory".into(),
                    "Configure optional memory extraction model",
                ),
                (
                    "/agents ambient".into(),
                    "Configure ambient model [session]",
                ),
                (
                    "/agents default".into(),
                    "Configure saved global agent defaults",
                ),
                (
                    "/agents global".into(),
                    "Configure saved global agent defaults",
                ),
            ]
        } else if prefix.starts_with("/subagent-model ") {
            vec![
                (
                    "/subagent-model inherit".into(),
                    "Use the current active model",
                ),
                (
                    "/subagent-model show".into(),
                    "Show the current subagent model policy",
                ),
            ]
        } else if prefix.starts_with("/autoreview ") || trimmed == "/autoreview" {
            let candidates = vec![
                (
                    "/autoreview status".into(),
                    "Show current autoreview status",
                ),
                ("/autoreview on".into(), "Enable end-of-turn autoreview"),
                ("/autoreview off".into(), "Disable end-of-turn autoreview"),
                ("/autoreview now".into(), "Launch a reviewer immediately"),
            ];
            return Some(if prefix.starts_with("/autoreview ") {
                self.rank_suggestions(input, candidates)
            } else {
                candidates
            });
        } else if prefix.starts_with("/autojudge ") || trimmed == "/autojudge" {
            let candidates = vec![
                ("/autojudge status".into(), "Show current autojudge status"),
                ("/autojudge on".into(), "Enable end-of-turn autojudge"),
                ("/autojudge off".into(), "Disable end-of-turn autojudge"),
                ("/autojudge now".into(), "Launch a judge immediately"),
            ];
            return Some(if prefix.starts_with("/autojudge ") {
                self.rank_suggestions(input, candidates)
            } else {
                candidates
            });
        } else if prefix.starts_with("/review ") || trimmed == "/review" {
            let candidates = vec![("/review".into(), "Launch a one-shot review immediately")];
            return Some(if prefix.starts_with("/review ") {
                self.rank_suggestions(input, candidates)
            } else {
                candidates
            });
        } else if prefix.starts_with("/judge ") || trimmed == "/judge" {
            let candidates = vec![("/judge".into(), "Launch a one-shot judge immediately")];
            return Some(if prefix.starts_with("/judge ") {
                self.rank_suggestions(input, candidates)
            } else {
                candidates
            });
        } else if trimmed == "/subagent-model" {
            return Some(vec![
                (
                    "/subagent-model show".into(),
                    "Show the current subagent model policy",
                ),
                (
                    "/subagent-model inherit".into(),
                    "Use the current active model",
                ),
            ]);
        } else if prefix.starts_with("/subagent ") {
            vec![
                (
                    "/subagent --type general ".into(),
                    "Launch a general-purpose subagent",
                ),
                (
                    "/subagent --model ".into(),
                    "Launch a subagent with an explicit model",
                ),
                (
                    "/subagent --continue ".into(),
                    "Resume an existing subagent session",
                ),
            ]
        } else if trimmed == "/subagent" {
            return Some(vec![(
                "/subagent ".into(),
                "Launch a subagent with a prompt",
            )]);
        } else if trimmed == "/model" || trimmed == "/models" {
            return Some(vec![(
                "/model".into(),
                "Open model picker or type `/model <name>`",
            )]);
        } else if trimmed == "/agents" {
            return Some(vec![(
                "/agents".into(),
                "Open instruction profile and role model picker",
            )]);
        } else {
            return None;
        };
        Some(self.rank_suggestions(input, candidates))
    }
}
