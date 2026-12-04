use super::*;
use crate::protocol::ServerEvent;
use crate::tui::TuiState as _;
use crate::tui::backend::RemoteConnection;
use crate::tui::dialog::{Dialog, DialogKey, ShellTask, TAIL_LINES, TaskTarget, TasksSnapshot};

#[derive(Default)]
pub(super) struct TasksUiState {
    pill_selected: bool,
    mouse_captured: bool,
    pending_stop: Option<u64>,
    local_stop: Option<std::sync::mpsc::Receiver<Result<bool, String>>>,
}

fn plain_task_id(id: &str) -> bool {
    std::path::Path::new(id)
        .file_name()
        .and_then(|name| name.to_str())
        == Some(id)
}

fn read_owned_status(
    manager: &crate::background::BackgroundTaskManager,
    task_id: &str,
    session_id: &str,
) -> Option<crate::background::TaskStatusFile> {
    use std::io::Read;
    const STATUS_BYTES: u64 = 64 * 1024;
    let path = manager.status_path_for(task_id);
    let file = match crate::tui::dialog::open_task_file(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            crate::logging::debug(&format!("Task status unavailable: {error}"));
            return None;
        }
    };
    let mut bytes = Vec::new();
    if let Err(error) = file.take(STATUS_BYTES + 1).read_to_end(&mut bytes) {
        crate::logging::debug(&format!("Task status read failed: {error}"));
        return None;
    }
    if bytes.len() > STATUS_BYTES as usize {
        crate::logging::debug("Task status exceeds the dialog metadata limit");
        return None;
    }
    match serde_json::from_slice::<crate::background::TaskStatusFile>(&bytes) {
        Ok(status) if status.task_id == task_id && status.session_id == session_id => Some(status),
        Ok(_) => None,
        Err(error) => {
            crate::logging::debug(&format!("Task status is invalid: {error}"));
            None
        }
    }
}

fn shell_snapshot(
    row: &crate::tui::BackgroundTaskRow,
    session_id: &str,
    manager: Option<&crate::background::BackgroundTaskManager>,
) -> ShellTask {
    use crate::bus::BackgroundTaskStatus;
    use crate::tui::BackgroundTaskRowStatus;
    let status = manager
        .filter(|_| plain_task_id(&row.task_id))
        .and_then(|manager| read_owned_status(manager, &row.task_id, session_id));
    let state = match (row.status, status.as_ref().map(|status| &status.status)) {
        (BackgroundTaskRowStatus::Running, Some(BackgroundTaskStatus::Completed)) => {
            BackgroundTaskRowStatus::Completed
        }
        (BackgroundTaskRowStatus::Running, Some(BackgroundTaskStatus::Failed)) => {
            BackgroundTaskRowStatus::Failed
        }
        _ => row.status,
    };
    let runtime_secs = status.as_ref().and_then(|status| {
        if state != BackgroundTaskRowStatus::Running {
            return status.duration_secs.map(|seconds| seconds as u64);
        }
        match chrono::DateTime::parse_from_rfc3339(&status.started_at) {
            Ok(started) => Some(
                (chrono::Utc::now() - started.with_timezone(&chrono::Utc))
                    .num_seconds()
                    .max(0) as u64,
            ),
            Err(_) => None,
        }
    });
    let output = match (manager, &status) {
        (Some(manager), Some(_)) => {
            crate::tui::dialog::read_output_tail(&manager.output_path_for(&row.task_id), TAIL_LINES)
        }
        _ => None,
    };
    ShellTask {
        task_id: row.task_id.clone(),
        label: row.label.clone(),
        status: state,
        runtime_secs,
        exit_code: status.as_ref().and_then(|status| status.exit_code),
        error: status.and_then(|status| status.error),
        output,
    }
}

impl App {
    pub(super) fn handle_tasks_command(&mut self, input: &str) -> bool {
        if input.split_whitespace().next() != Some("/tasks") {
            return false;
        }
        if input.trim() == "/tasks" {
            self.open_tasks_dialog();
        } else {
            self.set_status_notice("Usage: /tasks");
        }
        true
    }

    fn tasks_snapshot(&self) -> TasksSnapshot {
        // SSH task IDs name files on the host, never files on this computer.
        let manager = if crate::tui::is_ssh_remote() {
            None
        } else {
            Some(crate::background::global())
        };
        let owner = super::commands::active_session_id(self);
        TasksSnapshot {
            shells: self
                .background_task_rows
                .iter()
                .map(|row| shell_snapshot(row, &owner, manager))
                .collect(),
            agents: self.inline_swarm_members(),
            taken_at: Some(Instant::now()),
        }
    }

    pub(super) fn open_tasks_dialog(&mut self) {
        self.tasks_ui.pill_selected = false;
        self.request_full_repaint();
        self.cancel_prompt_history_search();
        self.inline_interactive_state = None;
        self.dialog = Some(Dialog::tasks(self.tasks_snapshot()));
    }

    pub(super) fn close_dialog(&mut self) {
        self.dialog = None;
        self.tasks_ui.pill_selected = false;
        self.request_full_repaint();
    }

    fn task_status(&mut self, message: String) {
        let message = crate::tui::dialog::single_line(&message);
        self.request_full_repaint();
        if let Some(dialog) = self.dialog.as_mut().filter(|dialog| dialog.is_tasks()) {
            dialog.set_status(Some(message));
        } else {
            self.set_status_notice(message);
        }
    }

    pub(super) fn tasks_session_changed(&mut self, session_id: &str) {
        if self
            .remote_session_id
            .as_deref()
            .is_some_and(|current| current != session_id)
        {
            self.close_dialog();
        }
    }

    pub(super) fn reset_tasks_connection(&mut self) {
        if self.tasks_ui.pending_stop.take().is_some() {
            self.task_status(
                "Connection lost before stop confirmation; check the task after reconnecting"
                    .into(),
            );
        }
    }

    pub(super) fn refresh_tasks_dialog(&mut self) -> bool {
        let mut changed = false;
        if let Some(receiver) = self.tasks_ui.local_stop.as_ref() {
            let result = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Task stop worker ended without a result".into()))
                }
            };
            if let Some(result) = result {
                self.tasks_ui.local_stop = None;
                self.task_status(match result {
                    Ok(true) => "Task stopped".into(),
                    Ok(false) => "Task is no longer running".into(),
                    Err(error) => format!("Could not stop: {error}"),
                });
                changed = true;
            }
        }
        if self.dialog.as_ref().is_some_and(Dialog::tasks_refresh_due) {
            let snapshot = self.tasks_snapshot();
            if let Some(dialog) = self.dialog.as_mut() {
                dialog.set_tasks(snapshot);
            }
            changed = true;
        }
        changed
    }

    fn task_pill_selectable(&self) -> bool {
        self.input.is_empty()
            && self.pending_images.is_empty()
            && self.pasted_contents.is_empty()
            && crate::tui::dialog::task_pill(
                &self.background_task_rows,
                &self.inline_swarm_members(),
            )
            .is_some()
    }

    pub(super) fn tasks_pill_selected(&self) -> bool {
        self.tasks_ui.pill_selected && self.task_pill_selectable()
    }

    pub(super) fn handle_task_pill_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        if std::mem::take(&mut self.tasks_ui.pill_selected) && self.task_pill_selectable() {
            self.request_full_repaint();
            return match code {
                KeyCode::Down | KeyCode::Enter if modifiers.is_empty() => {
                    self.open_tasks_dialog();
                    true
                }
                KeyCode::Esc | KeyCode::Up if modifiers.is_empty() => true,
                _ => false,
            };
        }
        if code != KeyCode::Down
            || !modifiers.is_empty()
            || self.auto_scroll_paused
            || self.pending_history_anchor.is_some()
            || self.inline_interactive_state.is_some()
            || self.copy_selection_mode
            || self.diff_pane_focus
            || (self.diagram_focus && self.diagram_available())
        {
            return false;
        }
        self.tasks_ui.pill_selected = self.task_pill_selectable();
        if self.tasks_ui.pill_selected {
            self.request_full_repaint();
        }
        self.tasks_ui.pill_selected
    }

    pub(super) fn handle_dialog_mouse(&mut self, mouse: MouseEvent) -> bool {
        if self.dialog.is_none() && !self.tasks_ui.mouse_captured {
            return false;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => self.tasks_ui.mouse_captured = true,
            MouseEventKind::Up(MouseButton::Left) => self.tasks_ui.mouse_captured = false,
            _ => {}
        }
        true
    }

    fn dialog_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Option<DialogKey> {
        match self.dialog.as_mut()?.handle_key(code, modifiers) {
            DialogKey::Handled => None,
            DialogKey::Close => {
                self.close_dialog();
                None
            }
            DialogKey::EnterAgent(session_id) => {
                self.close_dialog();
                let members = self.inline_swarm_members();
                let order = crate::tui::info_widget::swarm_gallery::members_display_order(&members);
                if let Some(index) = order.iter().position(|id| id == &session_id) {
                    self.swarm_panel_selected = index;
                    self.enter_selected_swarm_agent();
                } else {
                    self.set_status_notice("That agent is no longer in this swarm");
                }
                None
            }
            action @ (DialogKey::StopTask(_) | DialogKey::Rewind(..)) => Some(action),
        }
    }

    pub(super) fn handle_dialog_key_offline(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if self.dialog.is_none() {
            return false;
        }
        let action = self.dialog_key(code, modifiers);
        if let Some(DialogKey::Rewind(id, mode)) = action {
            if self.is_remote {
                self.rewind_dialog_error("Reconnect before restoring a checkpoint".into());
            } else {
                self.rewind_ui.local_restore = Some((id, mode));
            }
            return true;
        }
        if let Some(DialogKey::StopTask(target)) = action {
            if self.is_remote {
                self.task_status("Reconnect to the server before stopping a task".into());
                return true;
            }
            let TaskTarget::Shell(task_id) = target else {
                self.task_status("Connect to the server before stopping an agent".into());
                return true;
            };
            if self.tasks_ui.local_stop.is_some() {
                return true;
            }
            let Ok(handle) = tokio::runtime::Handle::try_current() else {
                self.task_status("Task stopping is unavailable outside the client runtime".into());
                return true;
            };
            let owner = super::commands::active_session_id(self);
            let (sender, receiver) = std::sync::mpsc::channel();
            self.tasks_ui.local_stop = Some(receiver);
            handle.spawn(async move {
                let manager = crate::background::global();
                let result = if !plain_task_id(&task_id)
                    || !manager.task_belongs_to_session(&task_id, &owner).await
                {
                    Err("Task does not belong to this session".into())
                } else {
                    manager
                        .cancel(&task_id)
                        .await
                        .map_err(|error| error.to_string())
                };
                if sender.send(result).is_err() {
                    crate::logging::debug("Task stop result no longer has a client");
                }
            });
        }
        true
    }

    pub(super) async fn handle_dialog_key_remote(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        remote: &mut RemoteConnection,
    ) -> bool {
        if self.dialog.is_none() {
            return false;
        }
        let action = self.dialog_key(code, modifiers);
        if let Some(DialogKey::Rewind(id, mode)) = action {
            super::rewind::restore_remote(self, remote, id, mode).await;
            return true;
        }
        if let Some(DialogKey::StopTask(target)) = action {
            if self.tasks_ui.pending_stop.is_some() {
                self.task_status("Wait for the current stop request".into());
                return true;
            }
            let sent = match target {
                TaskTarget::Shell(id) => {
                    remote.runtime_command("background_cancel", vec![id]).await
                }
                TaskTarget::Agent(id) => remote.stop_swarm_member(id).await,
            };
            match sent {
                Ok(id) => {
                    // This UI owns replies; a scoped turn may use the same numeric ID.
                    remote.finish_runtime_command(id);
                    self.tasks_ui.pending_stop = Some(id);
                }
                Err(error) => self.task_status(format!("Could not stop: {error}")),
            }
        }
        true
    }

    pub(super) fn handle_task_stop_event(&mut self, event: &ServerEvent) -> bool {
        let (id, result) = match event {
            ServerEvent::Error { id, message, .. } => (*id, Err(message.as_str())),
            ServerEvent::Done { id } | ServerEvent::RuntimeCommandResult { id, .. } => {
                (*id, Ok(()))
            }
            _ => return false,
        };
        if self.tasks_ui.pending_stop != Some(id) {
            return false;
        }
        self.tasks_ui.pending_stop = None;
        self.task_status(match result {
            Ok(()) => "Stop requested; waiting for task status".into(),
            Err(error) => format!("Could not stop: {error}"),
        });
        true
    }
}

#[cfg(test)]
#[path = "tasks_dialog_storage_tests.rs"]
mod tests;
