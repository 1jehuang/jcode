//! Only coarse committed actions and layout facts. No command arguments,
//! composer text, picker labels, key events, or terminal contents.
use super::App;
use crate::serverless::gateway::client_view::{Action, Choice, Event, MAX_ACTIONS};

#[derive(Default)]
pub(super) struct Observation {
    actions: Vec<Event>,
    skipped: u64,
    #[cfg(test)]
    capture_only: bool,
}

impl Observation {
    fn append(&mut self, action: Action) {
        if self.actions.len() == MAX_ACTIONS {
            self.actions.remove(0);
            self.skipped += 1;
        }
        self.actions.push(Event {
            at_unix_s: chrono::Utc::now().timestamp() as u64,
            action,
        });
    }
}

impl App {
    fn can_record_ui(&self) -> bool {
        if self.is_replay || self.onboarding_sim_active() || crate::tui::is_ssh_remote() {
            return false;
        }
        #[cfg(test)]
        if self.observation.capture_only {
            return true;
        }
        crate::telemetry::TelemetryCategory::Features.enabled()
    }

    pub(super) fn note_setup_choice(&mut self, choice: Choice) {
        if self.can_record_ui() {
            self.observation.append(Action::Setup(choice));
        }
    }

    #[cfg(test)]
    pub(super) fn capture_setup_for_test(&mut self) {
        self.observation.capture_only = true;
    }

    #[cfg(test)]
    pub(super) fn setup_choices(&self) -> Vec<Choice> {
        self.observation
            .actions
            .iter()
            .filter_map(|e| match e.action {
                Action::Setup(choice) => Some(choice),
                _ => None,
            })
            .collect()
    }
}
