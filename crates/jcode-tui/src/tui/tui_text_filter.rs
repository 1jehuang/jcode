//! Terminal text filtering.

use super::*;

impl PickerKind {
    pub fn filter_text(&self, entry: &PickerEntry) -> String {
        match self {
            Self::Account => {
                let provider = entry
                    .active_option()
                    .map(|option| option.provider.as_str())
                    .unwrap_or("");
                let state = entry.account_state_label().unwrap_or("");
                format!("{} {} {}", entry.name, provider, state)
            }
            Self::Login => {
                let auth_kind = entry
                    .active_option()
                    .map(|option| option.provider.as_str())
                    .unwrap_or("");
                let state = entry
                    .active_option()
                    .map(|option| option.api_method.as_str())
                    .unwrap_or("");
                let detail = entry
                    .active_option()
                    .map(|option| option.detail.as_str())
                    .unwrap_or("");
                format!("{} {} {} {}", entry.name, auth_kind, state, detail)
            }
            Self::Usage => {
                let status = entry
                    .active_option()
                    .map(|option| option.provider.as_str())
                    .unwrap_or("");
                let window = entry
                    .active_option()
                    .map(|option| option.api_method.as_str())
                    .unwrap_or("");
                let detail = entry
                    .active_option()
                    .map(|option| option.detail.as_str())
                    .unwrap_or("");
                format!("{} {} {} {}", entry.name, status, window, detail)
            }
            Self::Model => entry.model_filter_text(&entry.name),
        }
    }
}

impl PickerEntry {
    pub(super) fn model_filter_text(&self, name: &str) -> String {
        let route = self.active_option();
        let provider = route.map(|option| option.provider.as_str()).unwrap_or("");
        let method = route.map(|option| option.api_method.as_str()).unwrap_or("");
        let detail = route.map(|option| option.detail.as_str()).unwrap_or("");
        // Include the pretty name so "opus 4.8" finds `claude-opus-4-8`.
        let pretty = crate::tui::app::helpers::model_names::pretty_known_model_family(name)
            .unwrap_or_default();
        // The label is what the row shows, so it must also match here.
        // Remote clients resolve it from the row's provider, not the
        // daemon's profile env marker.
        let configured_label = crate::tui::app::helpers::model_names::picker_model_display_name(
            name,
            route.map(|option| option.provider.as_str()),
        );
        format!("{name} {pretty} {configured_label} {provider} {method} {detail}")
    }
}
