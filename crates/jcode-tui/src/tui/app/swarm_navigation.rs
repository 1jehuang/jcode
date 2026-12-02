use super::App;
use crate::tui::TuiState as _;
use crossterm::event::{KeyCode, KeyModifiers};

#[derive(Default)]
pub(super) struct SwarmNavigation {
    connected: bool,
    // Keep the confirmed route until a return succeeds, including across reconnects.
    return_to: Option<(String, String)>,
    pending: Option<PendingNavigation>,
}

struct PendingNavigation {
    source: String,
    target: String,
    returning: bool,
}

impl App {
    pub(super) fn swarm_navigation_pending(&self) -> bool {
        self.swarm_navigation.pending.is_some()
    }

    /// Move the swarm panel selection by `delta` (e.g. +1 for next, -1 for
    /// previous), saturating at the ends.
    pub(crate) fn move_swarm_panel_selection(&mut self, delta: isize) {
        let count = self.inline_swarm_members().len();
        if count == 0 {
            return;
        }
        let cur = self.swarm_panel_selected.min(count - 1) as isize;
        let next = (cur + delta).clamp(0, count as isize - 1);
        self.swarm_panel_selected = next as usize;
    }

    pub(super) fn handle_swarm_return_shortcut(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if self.swarm_navigation.return_to.is_none() && self.swarm_navigation.pending.is_none() {
            return false;
        }
        let is_return = (code == KeyCode::Char('b') && modifiers == KeyModifiers::ALT)
            || crate::tui::keybind::shortcut_char_for_macos_option_key(code, modifiers)
                == Some('b');
        if is_return {
            self.return_to_swarm_parent();
        }
        is_return
    }

    fn swarm_navigation_has_work(&self) -> bool {
        self.is_processing
            || self.pending_turn
            || self.pending_queued_dispatch
            || self.pending_provider_failover.is_some()
            || self.should_quit
            || self.cloud_job.is_some()
            || self.pending_cloud_handoff.is_some()
            || self.cloud_handoff_requested.is_some()
            || self.pending_fallback_resend.is_some()
            || self.has_unsent_handoff_work(None)
            || !self.queued_images.is_empty()
    }

    fn can_start_swarm_navigation(&mut self) -> bool {
        if self.swarm_navigation.pending.is_some()
            || self.workspace_client.pending_resume_session().is_some()
            || self.wait_for_prompt_history_switch()
        {
            self.set_status_notice("Wait for the current session switch to finish");
            return false;
        }
        if !self.is_remote
            || !self.swarm_navigation.connected
            || self.remote_session_id.is_none()
            || self.remote_session_facts_provisional
        {
            self.set_status_notice("Wait for the remote session to connect");
            return false;
        }
        if self.swarm_navigation_has_work() {
            self.set_status_notice("Finish or stash pending work before switching swarm sessions");
            return false;
        }
        true
    }

    pub(super) fn enter_selected_swarm_agent(&mut self) {
        if !self.can_start_swarm_navigation() {
            return;
        }
        let members = self.inline_swarm_members();
        let order = crate::tui::info_widget::swarm_gallery::members_display_order(&members);
        let index = self.swarm_panel_selected.min(order.len().saturating_sub(1));
        let Some(target) = order.get(index).cloned() else {
            self.set_status_notice("No swarm agent selected");
            return;
        };
        let source = super::commands::active_session_id(self);
        if target == source {
            return;
        }
        self.queue_swarm_navigation(source, target, false);
    }

    fn return_to_swarm_parent(&mut self) {
        if !self.can_start_swarm_navigation() {
            return;
        }
        let Some((parent, child)) = self.swarm_navigation.return_to.clone() else {
            return;
        };
        if super::commands::active_session_id(self) != child {
            self.swarm_navigation.return_to = None;
            return;
        }
        self.queue_swarm_navigation(child, parent, true);
    }

    fn queue_swarm_navigation(&mut self, source: String, target: String, returning: bool) {
        self.swarm_navigation.pending = Some(PendingNavigation {
            source,
            target: target.clone(),
            returning,
        });
        self.queue_prompt_history_resume(target);
        self.swarm_panel_focused = false;
        self.swarm_panel_full_page = false;
        self.set_status_notice("Switching swarm session…");
    }

    pub(super) fn cancel_pending_swarm_navigation(&mut self) {
        if let Some(pending) = self.swarm_navigation.pending.take() {
            self.workspace_client
                .discard_pending_resume_session(&pending.target);
        }
    }

    pub(super) fn prepare_swarm_navigation_resume(&mut self, target: &str) {
        if self
            .swarm_navigation
            .pending
            .as_ref()
            .is_some_and(|pending| pending.target != target)
        {
            self.cancel_pending_swarm_navigation();
        }
    }

    pub(super) fn observe_swarm_navigation_session(&mut self, session_id: &str) -> bool {
        let was_connected = std::mem::replace(&mut self.swarm_navigation.connected, true);
        if let Some(pending) = self.swarm_navigation.pending.take() {
            if session_id == pending.source && was_connected {
                self.swarm_navigation.pending = Some(pending);
                // A source catalog snapshot must not acknowledge the target switch.
                return false;
            }
            self.workspace_client
                .discard_pending_resume_session(&pending.target);
            if session_id == pending.target {
                self.swarm_navigation.return_to = if pending.returning {
                    None
                } else {
                    self.set_status_notice(format!(
                        "Swarm session · {} return to parent",
                        jcode_tui_core::keybind::alt_chord_lower("b")
                    ));
                    Some((pending.source, pending.target))
                };
                return true;
            }
        }
        if self
            .swarm_navigation
            .return_to
            .as_ref()
            .is_some_and(|(_, child)| child != session_id)
        {
            self.swarm_navigation.return_to = None;
        }
        true
    }

    pub(super) fn reset_swarm_navigation_connection(&mut self) {
        self.swarm_navigation.connected = false;
        if let Some(pending) = self.swarm_navigation.pending.as_ref() {
            self.workspace_client
                .discard_pending_resume_session(&pending.target);
            // Retain intent and journal ownership until the new connection identifies itself.
            self.prompt_history_scope.switch_request = None;
        }
    }

    pub(super) fn hold_swarm_navigation_until_ready(&mut self, has_history: bool) -> bool {
        if self.swarm_navigation.pending.is_none()
            || self.prompt_history_scope.switch_request.is_some()
        {
            return false;
        }
        if !self.swarm_navigation.connected {
            return true;
        }
        if self
            .swarm_navigation
            .pending
            .as_ref()
            .is_some_and(|pending| {
                self.workspace_client.pending_resume_session() != Some(pending.target.as_str())
            })
        {
            self.cancel_prompt_history_switch();
            return false;
        }
        // Work can arrive between the keypress and this tick; never move it later.
        if self.swarm_navigation_has_work() {
            self.cancel_prompt_history_switch();
            self.set_status_notice("Swarm switch cancelled because work is pending");
            return true;
        }
        !has_history
    }
}

#[cfg(test)]
#[path = "swarm_navigation_tests.rs"]
mod tests;
