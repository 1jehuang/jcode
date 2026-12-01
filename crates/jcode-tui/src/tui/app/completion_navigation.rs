//! Purpose: navigate and accept completion suggestions without changing command execution.
//! Invariants: Account commands retain Enter ownership; draft changes retain undo state.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/completion_navigation.rs
//! ├── crates/jcode-tui/src/tui/app/auth.rs
//! └── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs
//! Inbound consuming file tree:
//! crates/jcode-tui/src/tui/app/completion_navigation.rs
//! ├── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs
//! └── crates/jcode-tui/src/tui/app/tests/completion_contract_boundaries.rs
use super::*;

impl App {
    fn clamp_command_suggestion_selection(&mut self) -> Vec<(String, &'static str)> {
        let suggestions = self.command_suggestions();
        self.command_suggestion_selected = if suggestions.is_empty() {
            0
        } else {
            self.command_suggestion_selected
                .min(suggestions.len().saturating_sub(1))
        };
        suggestions
    }
    pub(in crate::tui::app) fn move_command_suggestion_selection(&mut self, delta: i32) -> bool {
        let suggestions = self.clamp_command_suggestion_selection();
        if suggestions.is_empty() {
            return false;
        }
        self.command_suggestion_selected = (self.command_suggestion_selected as i32 + delta)
            .rem_euclid(suggestions.len() as i32)
            as usize;
        true
    }
    fn arrow_modifiers_allow_command_suggestion_navigation(modifiers: KeyModifiers) -> bool {
        !modifiers.intersects(
            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER | KeyModifiers::HYPER,
        )
    }
    pub(in crate::tui::app) fn handle_command_suggestion_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if self.command_suggestions().is_empty() {
            return false;
        }
        match code {
            KeyCode::Down
                if Self::arrow_modifiers_allow_command_suggestion_navigation(modifiers) =>
            {
                self.move_command_suggestion_selection(1)
            }
            KeyCode::Up if Self::arrow_modifiers_allow_command_suggestion_navigation(modifiers) => {
                self.move_command_suggestion_selection(-1)
            }
            KeyCode::Char('j') if modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_command_suggestion_selection(1)
            }
            KeyCode::Char('k') if modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_command_suggestion_selection(-1)
            }
            KeyCode::Enter if modifiers.is_empty() => self.accept_selected_command_suggestion(),
            _ => false,
        }
    }
    pub(in crate::tui::app) fn accept_selected_command_suggestion(&mut self) -> bool {
        if super::super::auth::requests_account_center(&self.input) {
            return false;
        }
        let suggestions = self.clamp_command_suggestion_selection();
        let Some((cmd, _)) = suggestions.get(self.command_suggestion_selected).cloned() else {
            return false;
        };
        if cmd == self.input.trim()
            || super::super::auth::same_account_command(self.input.trim(), &cmd)
        {
            return false;
        }
        self.remember_input_undo_state();
        self.input = cmd;
        self.cursor_pos = self.input.len();
        self.tab_completion_state = None;
        self.command_suggestion_selected = 0;
        self.sync_model_picker_preview_from_input();
        true
    }
}
