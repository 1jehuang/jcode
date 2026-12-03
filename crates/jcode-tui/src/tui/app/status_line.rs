use super::App;
use crate::tui::TuiState;
use crate::tui::status_line_command::{
    ContextWindow, Effort, ModelInfo, RunEnv, StatusLineInput, StatusLinePayload,
    StatusLineSettings, StatusLineTrigger, Workspace,
};

impl App {
    fn status_line_reasoning_effort(&self) -> Option<String> {
        if self.is_remote || self.is_replay_runtime() {
            self.remote_reasoning_effort.clone()
        } else {
            self.provider.reasoning_effort()
        }
    }

    /// Run `[display] status_line_command` when due and collect its output.
    /// Returns true when the rows under the composer changed.
    pub(super) fn poll_status_line(&mut self) -> bool {
        let display = &crate::config::config().display;
        if display.status_line_command().is_none() && self.status_line.rows().is_empty() {
            return false;
        }
        let settings = StatusLineSettings::from_display(display);
        let (columns, lines) = crossterm::terminal::size().unwrap_or((0, 0));
        let trigger = StatusLineTrigger {
            command: display.status_line_command().map(str::to_string),
            session_id: self.current_session_id(),
            provider: TuiState::provider_name(self),
            model: TuiState::provider_model(self),
            reasoning_effort: self.status_line_reasoning_effort(),
            columns,
            message_count: self.display_messages_version() as usize,
            processing: self.is_processing,
        };
        let mut state = std::mem::take(&mut self.status_line);
        let changed = state.poll(
            settings.as_ref(),
            trigger,
            std::time::Instant::now(),
            || self.status_line_input(columns, lines),
        );
        self.status_line = state;
        changed
    }

    fn status_line_input(&self, columns: u16, lines: u16) -> StatusLineInput {
        let working_dir = self.working_dir();
        StatusLineInput {
            env: RunEnv {
                cwd: working_dir.clone(),
                columns,
                lines,
            },
            payload: self.status_line_payload(working_dir, columns),
        }
    }

    fn status_line_payload(&self, working_dir: Option<String>, columns: u16) -> StatusLinePayload {
        let session_id = self.current_session_id();
        let session_file = session_id
            .as_deref()
            .and_then(|id| path_field("session_file", crate::session::session_path(id)));
        let non_empty = |value: String| (!value.is_empty()).then_some(value);
        let model = non_empty(TuiState::provider_model(self)).map(|id| ModelInfo {
            display_name: id.clone(),
            id,
        });
        StatusLinePayload {
            session_file,
            session_id,
            cwd: working_dir.clone(),
            workspace: Workspace {
                current_dir: working_dir.clone(),
                project_dir: working_dir,
            },
            jcode_home: path_field("jcode_home", crate::storage::jcode_dir()),
            provider: non_empty(TuiState::provider_name(self)),
            model,
            version: env!("CARGO_PKG_VERSION"),
            effort: self
                .status_line_reasoning_effort()
                .and_then(non_empty)
                .map(|level| Effort { level }),
            context_window: ContextWindow::new(
                TuiState::context_limit(self),
                self.current_stream_context_tokens(),
            ),
            columns,
            skills: crate::tui::status_line_command::transcript_skills(
                self.display_messages(),
                self.active_skill.clone(),
            ),
        }
    }
}

fn path_field(name: &str, path: anyhow::Result<std::path::PathBuf>) -> Option<String> {
    match path {
        Ok(path) => Some(path.to_string_lossy().into_owned()),
        Err(err) => {
            crate::logging::debug(&format!("status line {name} unavailable: {err:#}"));
            None
        }
    }
}
