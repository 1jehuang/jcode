use super::super::inline_interactive::{PickerAction, picker_is_runtime_model_picker};
use super::{App, DisplayMessage};

impl App {
    pub(crate) fn set_selected_model_as_sidecar(&mut self) {
        let Some(model_spec) = (|| {
            let picker = self.inline_interactive_state.as_ref()?;
            if !picker_is_runtime_model_picker(picker) || picker.filtered.is_empty() {
                return None;
            }
            let idx = picker.filtered[picker.selected];
            let entry = picker.entries.get(idx)?;
            if !matches!(entry.action, PickerAction::Model) {
                return None;
            }
            let route = entry.options.get(entry.selected_option)?;
            // The routed spec keeps the OpenAI-compatible profile prefix so
            // memory extraction runs through the selected gateway, not the
            // coordinator's provider or a native account.
            Some(super::super::inline_interactive::picker_route_model_spec(
                entry, route,
            ))
        })() else {
            return;
        };

        if crate::tui::is_ssh_remote() {
            // The sidecar model is a laptop-side memory-extraction setting;
            // writing it from the SSH picker would silently change the wrong
            // host's config while the remote session keeps its own setup.
            self.set_status_notice("Sidecar selection is laptop-only; not available in SSH mode");
            return;
        }
        match crate::config::Config::set_memory_model(&model_spec) {
            Ok(()) => {
                self.set_status_notice(format!("Sidecar → {}", model_spec));
                self.push_display_message(DisplayMessage::system(format!(
                    "Set memory sidecar model to {}. Memory extractions will use this model.",
                    model_spec
                )));
            }
            Err(e) => self.set_status_notice(format!("Failed to set sidecar: {}", e)),
        }
    }
}
