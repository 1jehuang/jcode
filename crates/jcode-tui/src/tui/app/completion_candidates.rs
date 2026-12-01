//! Purpose: rank native and dynamic command suggestions and cache built-in candidates.
//! Invariants: Literal prefixes outrank fuzzy matches; built-ins precede skills; cache invalidation is explicit.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/completion_candidates.rs
//! ├── crates/jcode-protocol/src/command/native.rs
//! ├── crates/jcode-tui/src/tui/app.rs
//! ├── crates/jcode-tui/src/tui/fuzzy.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-tui/src/tui/app/completion_candidates.rs
//! ├── crates/jcode-tui/src/tui/app/completion_arguments_accounts.rs
//! ├── crates/jcode-tui/src/tui/app/completion_arguments_agents.rs
//! ├── crates/jcode-tui/src/tui/app/completion_arguments_connection.rs
//! ├── crates/jcode-tui/src/tui/app/completion_arguments_presentation.rs
//! ├── crates/jcode-tui/src/tui/app/completion_arguments_session.rs
//! ├── crates/jcode-tui/src/tui/app/completion_arguments_settings.rs
//! └── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs

use crate::protocol::command::native::native_command_entries;
use crate::tui::app::{App, CommandCandidatesCache};

impl App {
    pub(in crate::tui::app) fn rank_suggestions(
        &self,
        needle: &str,
        candidates: Vec<(String, &'static str)>,
    ) -> Vec<(String, &'static str)> {
        let needle = needle.to_lowercase();
        let mut scored: Vec<(u8, i32, String, &'static str)> = Vec::new();
        for (cmd, help) in candidates {
            let lower = cmd.to_lowercase();
            if lower.starts_with(&needle) {
                scored.push((1, i32::MAX, cmd, help));
            } else if let Some(score) = crate::tui::fuzzy::fuzzy_score(&needle, &lower) {
                scored.push((0, score, cmd, help));
            }
        }
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.len().cmp(&b.2.len()))
                .then_with(|| a.2.cmp(&b.2))
        });
        scored
            .into_iter()
            .map(|(_, _, cmd, help)| (cmd, help))
            .collect()
    }

    pub(super) fn command_candidates(&self) -> Vec<(String, &'static str)> {
        if let Some(cache) = self.command_candidates_cache.borrow().as_ref() {
            return cache.candidates.clone();
        }
        let mut seen = std::collections::HashSet::new();
        let mut commands: Vec<(String, &'static str)> = native_command_entries()
            .filter_map(|(name, help)| {
                let name = name.to_string();
                seen.insert(name.clone()).then_some((name, help))
            })
            .collect();
        for skill in self.current_skills_snapshot().list() {
            let command = format!("/{}", skill.name);
            if seen.insert(command.clone()) {
                commands.push((command, "Activate skill"));
            }
        }
        if self.is_remote && !self.remote_skills.is_empty() {
            for skill in &self.remote_skills {
                let command = format!("/{skill}");
                if seen.insert(command.clone()) {
                    commands.push((command, "Activate skill"));
                }
            }
        }
        *self.command_candidates_cache.borrow_mut() = Some(CommandCandidatesCache {
            candidates: commands.clone(),
        });
        commands
    }

    pub(in crate::tui::app) fn invalidate_command_candidates_cache(&self) {
        *self.command_candidates_cache.borrow_mut() = None;
    }
}
