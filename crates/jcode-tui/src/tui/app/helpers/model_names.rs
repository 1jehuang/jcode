//! Human-friendly model names live in `jcode-provider-core` so the TUI and
//! Jcode Desktop render identical labels.
pub(crate) use jcode_provider_core::model_names::{
    pretty_known_model_family, pretty_model_display_name,
};

/// Short label for a named-provider model, from `[providers.<profile>.models]`
/// `name = "..."` in config.toml. `None` keeps the raw id everywhere.
///
/// Only the active named profile's labels apply, so two profiles listing the
/// same model id never fight over the row text.
pub(crate) fn named_profile_model_display_label(model_id: &str) -> Option<String> {
    let profile_ids = crate::provider::active_named_profile_ids();
    if profile_ids.is_empty() {
        return None;
    }
    let labels = crate::provider::named_profile_model_labels();
    profile_ids
        .iter()
        .find_map(|profile_id| labels.get(&(profile_id.clone(), model_id.to_string())).cloned())
}
