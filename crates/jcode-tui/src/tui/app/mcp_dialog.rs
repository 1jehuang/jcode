//! Purpose: own MCP control jobs independently of chat turns and modal lifetime.

use super::*;
use crate::protocol::ServerEvent;
use crate::tui::backend::RemoteConnection;
use crate::tui::dialog::Dialog;
use serde_json::Value;

type McpResult = std::result::Result<(Value, String), String>;

#[derive(Default)]
pub(super) struct McpUiState {
    queued: Option<(String, Vec<String>)>,
    pending: Option<Pending>,
    local: Option<(String, mpsc::Receiver<McpResult>)>,
    supported: Option<bool>,
    retired: std::collections::VecDeque<u64>,
}

struct Pending {
    id: u64,
    owner: String,
    capabilities: bool,
    started: Instant,
    warned: bool,
}

impl App {
    pub(super) fn handle_mcp_command(&mut self, input: &str) -> bool {
        if input.split_whitespace().next() != Some("/mcp") {
            return false;
        }
        if input.trim() != "/mcp" {
            self.set_status_notice("Usage: /mcp (inspect and manage this session's MCP servers)");
            return true;
        }
        if self.is_replay_runtime() {
            self.set_status_notice("MCP management is unavailable during replay");
            return true;
        }
        if self.wait_for_prompt_history_switch() {
            return true;
        }
        self.close_dialog();
        self.cancel_prompt_history_search();
        self.inline_interactive_state = None;
        self.dialog = Some(Dialog::mcp());
        self.capture_mcp_action();
        self.poll_mcp_local();
        true
    }

    pub(super) fn capture_mcp_action(&mut self) {
        let Some(args) = self.dialog.as_mut().and_then(Dialog::take_mcp_action) else {
            return;
        };
        if self.wait_for_prompt_history_switch() {
            self.mcp_notice(
                "Wait for the session switch, then refresh MCP state".into(),
                false,
            );
            return;
        }
        let owner = super::commands::active_session_id(self);
        let state = &mut self.tasks_ui.mcp;
        let current_pending = state.pending.as_ref().is_some_and(|job| job.owner == owner)
            || state
                .local
                .as_ref()
                .is_some_and(|(session, _)| session == &owner);
        if state.queued.is_none() && !current_pending {
            state.queued = Some((owner, args));
        } else {
            self.mcp_notice("Wait for the current MCP operation".into(), true);
        }
    }

    fn mcp_notice(&mut self, message: String, busy: bool) {
        self.request_full_repaint();
        if let Some(dialog) = self.dialog.as_mut().filter(|dialog| dialog.is_mcp()) {
            dialog.mcp_status(message, busy);
        } else {
            self.set_status_notice(crate::tui::dialog::single_line(&message));
        }
    }

    fn finish_mcp(&mut self, owner: &str, result: McpResult) {
        if owner != super::commands::active_session_id(self) {
            return;
        }
        match result {
            Ok((data, message)) => {
                self.request_full_repaint();
                if let Some(dialog) = self.dialog.as_mut().filter(|dialog| dialog.is_mcp()) {
                    dialog.set_mcp_result(data, message);
                } else if data["action_status"] == "requires_terminal" {
                    self.set_status_notice("MCP authentication instructions received; reopen /mcp and request them again to view the host arguments");
                } else {
                    self.set_status_notice(crate::tui::dialog::single_line(&message));
                }
            }
            Err(error) => self.mcp_notice(format!("MCP: {error}"), false),
        }
    }

    pub(super) fn poll_mcp_local(&mut self) -> bool {
        if self.is_remote || crate::tui::is_ssh_remote() {
            return false;
        }
        let mut changed = false;
        if let Some((_, receiver)) = &self.tasks_ui.mcp.local {
            let result = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(
                    "MCP worker ended without a result; inspect before retrying".into(),
                )),
            };
            if let Some(result) = result {
                if let Some((owner, _)) = self.tasks_ui.mcp.local.take() {
                    self.finish_mcp(&owner, result);
                }
                changed = true;
            }
        }
        if self.tasks_ui.mcp.local.is_some() {
            return changed;
        }
        let Some((owner, args)) = self.tasks_ui.mcp.queued.take() else {
            return changed;
        };
        if owner != super::commands::active_session_id(self) {
            return true;
        }
        if self.wait_for_prompt_history_switch() {
            self.mcp_notice(
                "Wait for the session switch, then refresh MCP state".into(),
                false,
            );
            return true;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.mcp_notice("MCP controls require the client runtime".into(), false);
            return true;
        };
        let controller = crate::tool::mcp::McpManagementTool::new(Arc::clone(&self.mcp_manager))
            .with_registry(self.registry.clone());
        let (sender, receiver) = mpsc::channel();
        self.tasks_ui.mcp.local = Some((owner, receiver));
        handle.spawn(async move {
            let result = controller
                .runtime_command(&args)
                .await
                .map_err(|error| format!("{error:#}"));
            if sender.send(result).is_err() {
                crate::logging::debug("MCP client ended before its control result");
            }
        });
        true
    }

    pub(super) async fn dispatch_mcp_control(&mut self, remote: &mut RemoteConnection) -> bool {
        if let Some(pending) = &mut self.tasks_ui.mcp.pending {
            if !pending.warned && pending.started.elapsed() >= Duration::from_secs(10) {
                pending.warned = true;
                self.mcp_notice("MCP result is unconfirmed; reconnect and inspect before retrying. No action will be replayed automatically.".into(),true);
                return true;
            }
            return false;
        }
        let Some((owner, _)) = &self.tasks_ui.mcp.queued else {
            return false;
        };
        let owner = owner.clone();
        if owner != super::commands::active_session_id(self) {
            self.tasks_ui.mcp.queued = None;
            return false;
        }
        if self.wait_for_prompt_history_switch() {
            self.tasks_ui.mcp.queued = None;
            self.mcp_notice(
                "Wait for the session switch, then refresh MCP state".into(),
                false,
            );
            return true;
        }
        match self.tasks_ui.mcp.supported {
            None => match remote.request_capabilities().await {
                Ok(id) => {
                    self.tasks_ui.mcp.pending = Some(Pending {
                        id,
                        owner,
                        capabilities: true,
                        started: Instant::now(),
                        warned: false,
                    })
                }
                Err(error) => {
                    self.tasks_ui.mcp.queued = None;
                    self.mcp_notice(format!("Could not query MCP capabilities: {error}"), false);
                }
            },
            Some(false) => {
                self.tasks_ui.mcp.queued = None;
                self.mcp_notice(
                    "This daemon does not support MCP management. Upgrade it before using /mcp."
                        .into(),
                    false,
                );
            }
            Some(true) => {
                let Some((_, args)) = self.tasks_ui.mcp.queued.take() else {
                    return false;
                };
                match remote.runtime_command("mcp",args).await {
                    Ok(id) => {
                        remote.finish_runtime_command(id);
                        self.tasks_ui.mcp.pending = Some(Pending { id,owner,capabilities:false,started:Instant::now(),warned:false });
                    }
                    Err(error) => self.mcp_notice(format!("MCP write was not confirmed: {error}. Inspect after reconnecting before retrying."),false),
                }
            }
        }
        true
    }

    pub(super) fn handle_mcp_event(&mut self, event: &ServerEvent) -> bool {
        let result_id = match event {
            ServerEvent::Pong { id, .. }
            | ServerEvent::Error { id, .. }
            | ServerEvent::Ack { id }
            | ServerEvent::Done { id } => *id,
            ServerEvent::RuntimeCommandResult { id, command, .. } if command == "mcp" => *id,
            _ => return false,
        };
        let Some(pending) = &self.tasks_ui.mcp.pending else {
            return self.tasks_ui.mcp.retired.contains(&result_id)
                || matches!(event,ServerEvent::RuntimeCommandResult {command,..} if command == "mcp");
        };
        if pending.id != result_id {
            return self.tasks_ui.mcp.retired.contains(&result_id)
                || matches!(event,ServerEvent::RuntimeCommandResult {command,..} if command == "mcp");
        }
        if matches!(event, ServerEvent::Ack { .. }) {
            return true;
        }
        if pending.capabilities {
            if let ServerEvent::Pong { capabilities, .. } = event {
                let supported = ["runtime_commands", "mcp_management"]
                    .iter()
                    .all(|required| capabilities.iter().any(|value| value.as_str() == *required));
                let Some(pending) = self.tasks_ui.mcp.pending.take() else {
                    return false;
                };
                if pending.owner != super::commands::active_session_id(self) {
                    if self
                        .tasks_ui
                        .mcp
                        .queued
                        .as_ref()
                        .is_some_and(|(owner, _)| owner == &pending.owner)
                    {
                        self.tasks_ui.mcp.queued = None;
                    }
                } else {
                    self.tasks_ui.mcp.supported = Some(supported);
                    if !supported {
                        self.tasks_ui.mcp.queued = None;
                        self.mcp_notice("This daemon does not support MCP management. Upgrade it before using /mcp.".into(),false);
                    }
                }
                return true;
            }
            if matches!(event, ServerEvent::RuntimeCommandResult { .. }) {
                return true;
            }
            self.tasks_ui.mcp.queued = None;
        } else if matches!(event, ServerEvent::Pong { .. }) {
            return false;
        }
        let Some(pending) = self.tasks_ui.mcp.pending.take() else {
            return false;
        };
        if !pending.capabilities {
            // shortcut: retain 64 completed controls; use connection-wide ownership for older duplicates.
            self.tasks_ui.mcp.retired.push_back(pending.id);
            if self.tasks_ui.mcp.retired.len() > 64 {
                self.tasks_ui.mcp.retired.pop_front();
            }
        }
        let result = match event {
            ServerEvent::RuntimeCommandResult { data, message, .. } => {
                Ok((data.clone(), message.clone()))
            }
            ServerEvent::Error { message, .. } => Err(message.clone()),
            _ => {
                Err("MCP command ended without an inspection result; refresh before acting".into())
            }
        };
        self.finish_mcp(&pending.owner, result);
        true
    }

    pub(super) fn mcp_session_changed(&mut self, session_id: &str) {
        let state = &mut self.tasks_ui.mcp;
        if let Some(pending) = &state.pending
            && pending.owner != session_id
        {
            // The daemon keeps accepted jobs but withholds replies after a session switch.
            let id = pending.id;
            state.pending = None;
            state.retired.push_back(id);
            if state.retired.len() > 64 {
                state.retired.pop_front();
            }
        }
        if state
            .queued
            .as_ref()
            .is_some_and(|(owner, _)| owner != session_id)
        {
            state.queued = None;
        }
    }

    pub(super) fn reset_mcp_connection(&mut self) {
        self.tasks_ui.mcp.pending = None;
        self.tasks_ui.mcp.queued = None;
        self.tasks_ui.mcp.supported = None;
        self.tasks_ui.mcp.retired.clear();
        if let Some(dialog) = self.dialog.as_mut().filter(|dialog| dialog.is_mcp()) {
            dialog.reset_mcp_snapshot(
                "Connection changed; refresh MCP state. Unconfirmed actions were not replayed.",
            );
        }
    }
}

#[cfg(test)]
#[path = "mcp_dialog_tests.rs"]
mod tests;
