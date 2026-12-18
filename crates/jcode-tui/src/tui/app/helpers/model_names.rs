//! Human-friendly model names live in `jcode-provider-core` so the TUI and
//! Jcode Desktop render identical labels.
pub(crate) use jcode_provider_core::model_names::{
    pretty_known_model_family, pretty_model_display_name, pretty_picker_model_name,
};

/// Short label for a named-provider model, from `[providers.<profile>.models]`
/// `name`. Only the active profile applies, so profiles never fight over a row.
pub(crate) fn named_profile_model_display_label(model_id: &str) -> Option<String> {
    let profile_ids = crate::provider::active_named_profile_ids();
    if profile_ids.is_empty() {
        return None;
    }
    let labels = crate::provider::named_profile_model_labels();
    profile_ids.iter().find_map(|profile_id| {
        labels
            .get(&(profile_id.clone(), model_id.to_string()))
            .cloned()
    })
}

/// Configured `name` for `model`, scoped to the provider the session reports.
///
/// Remote clients never carry the daemon's profile env markers, so the
/// provider label on the row or session has to resolve the profile too. Only
/// that profile's labels apply: two profiles listing the same wire id must
/// never fight over the text.
fn configured_model_display_label(model: &str, provider: Option<&str>) -> Option<String> {
    let model = model.trim();
    if model.is_empty() {
        return None;
    }
    if let Some(label) = named_profile_model_display_label(model) {
        return Some(label);
    }
    let providers = &crate::config::config().providers;
    let label_in = |profile: &crate::config::NamedProviderConfig| {
        profile
            .models
            .iter()
            .find(|entry| entry.id.trim() == model)
            .and_then(|entry| entry.name.as_deref())
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(ToString::to_string)
    };

    if let Some(provider) = provider.map(str::trim).filter(|label| !label.is_empty()) {
        if let Some(label) = providers.get(provider).and_then(&label_in) {
            return Some(label);
        }
        if let Some((_, profile)) = providers
            .iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(provider))
            && let Some(label) = label_in(profile)
        {
            return Some(label);
        }
        // Per-model overrides may name the profile explicitly
        // (`llmg-coding:together_ai/...`), so peel that prefix off.
        for (profile_id, profile) in providers {
            let prefix = format!("{profile_id}:");
            if let Some(bare) = model.strip_prefix(&prefix)
                && let Some(entry) = profile
                    .models
                    .iter()
                    .find(|entry| entry.id.trim() == bare.trim())
                && let Some(label) = entry
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
            {
                return Some(label.to_string());
            }
        }
    }
    None
}

/// Best human-readable name for a model id on any surface: the configured
/// `name` when the profile declares one, the curated form for known families,
/// else the `/model` picker prettifier (which drops routing namespaces such as
/// `accounts/fireworks/models/`). Raw ids survive only when nothing readable
/// can be derived. Requests keep using the raw id; this is display text only.
pub(crate) fn model_display_name(model: &str, provider: Option<&str>) -> String {
    let model = model.trim();
    if model.is_empty() {
        return String::new();
    }
    if let Some(label) = configured_model_display_label(model, provider) {
        return label;
    }
    if let Some(pretty) = pretty_known_model_family(model) {
        return pretty;
    }
    let pretty = pretty_picker_model_name(model);
    if pretty.trim().is_empty() {
        model.to_string()
    } else {
        pretty
    }
}

/// Same idea for the `/model` picker, which must keep an unfamiliar id
/// copy-pasteable: the configured name or curated family wins, and anything
/// else stays byte-exact instead of being prettified into a shorter guess.
pub(crate) fn picker_model_display_name(model: &str, provider: Option<&str>) -> String {
    let model = model.trim();
    if model.is_empty() {
        return String::new();
    }
    if let Some(label) = configured_model_display_label(model, provider) {
        return label;
    }
    pretty_known_model_family(model).unwrap_or_else(|| model.to_string())
}
