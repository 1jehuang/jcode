use super::*;

impl App {
    pub(super) fn handle_plugin_command(&mut self, input: &str) -> bool {
        let Some(command) = crate::tui::plugin_command::parse(input) else {
            return false;
        };
        if super::commands_dispatch::ssh_local_action_blocked(self, "Plugin management") {
            return true;
        }
        let command = match command {
            Ok(command) => command,
            Err(error) => {
                self.set_status_notice(error);
                return true;
            }
        };
        let directory = match super::commands::active_working_dir(self) {
            Some(directory) => directory,
            None => match std::env::current_dir() {
                Ok(directory) => directory,
                Err(error) => {
                    self.set_status_notice(format!("Cannot find plugin project: {error}"));
                    return true;
                }
            },
        };
        self.close_dialog();
        self.cancel_prompt_history_search();
        self.inline_interactive_state = None;
        self.dialog = Some(crate::tui::dialog::Dialog::plugins(directory, command));
        true
    }
}
