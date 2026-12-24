use super::App;

impl App {
    pub(super) fn refresh_status_command(&mut self) -> bool {
        let config = crate::config::config();
        // Over SSH the process would describe this machine, not the session's host.
        let command = config
            .display
            .status_command
            .as_deref()
            .filter(|_| !self.is_replay && !crate::tui::is_ssh_remote());
        let session = self.active_client_session_id().map(str::to_owned);
        self.status_command.refresh(
            command,
            session.as_deref(),
            self.session.working_dir.as_deref(),
        )
    }

    pub(super) fn run_status_item(&mut self, item: crate::tui::status_command::Item) {
        if let Some(id) = &item.click {
            self.status_command.click(id);
        }
        if let Some(text) = &item.copy {
            let copied = super::helpers::copy_to_clipboard(text);
            self.set_status_notice(if copied { "Copied" } else { "Copy failed" });
        }
        // Slash commands only: the queue also runs `!shell` input. The queue
        // keeps the draft in the composer and waits for a running turn.
        if let Some(command) = item.submit.filter(|command| command.starts_with('/')) {
            if self.is_processing {
                self.set_status_notice(format!("Queued {command} to run after this turn"));
            }
            self.queued_commands.push(command);
            self.queued_command_attachments.push(Vec::new());
        }
    }
}
