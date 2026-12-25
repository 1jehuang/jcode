//! Preserve explicit resume selection across cached-to-fresh updates.

use super::*;

impl SessionPicker {
    pub(super) fn toggle_selected_session(&mut self) {
        self.search_selection.stop();
        let Some(session_id) = self.selected_session().map(|session| session.id.clone()) else {
            return;
        };

        self.user_selection_intent = true;
        if !self.selected_session_ids.insert(session_id.clone()) {
            self.selected_session_ids.remove(&session_id);
        }
    }

    pub(super) fn apply_session_list_update(&mut self, update: SessionListUpdate) -> Result<bool> {
        let (sessions, finished) = match update {
            SessionListUpdate::Cached(sessions) => (sessions, false),
            SessionListUpdate::CloudUnavailable(warning) => {
                self.set_cloud_warning(warning);
                return Ok(false);
            }
            SessionListUpdate::Fresh(sessions) => (sessions?, true),
        };
        self.reseed_resume_grouped(sessions.0, sessions.1);
        Ok(finished)
    }

    pub(crate) fn reseed_resume_grouped(
        &mut self,
        server_groups: Vec<ServerGroup>,
        orphan_sessions: Vec<SessionInfo>,
    ) {
        // An automatic cached highlight may yield to the project default;
        // explicit navigation, marking, and typed searches must keep their choice.
        let apply_default = !self.user_selection_intent && self.search_query.is_empty();
        self.reseed_grouped(server_groups, orphan_sessions);
        if apply_default {
            self.apply_resume_project_scope_default();
        }
    }
}
