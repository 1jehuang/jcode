//! Human-friendly model names live in `jcode-provider-core` so the TUI and
//! Jcode Desktop render identical labels.
pub(crate) use jcode_provider_core::model_names::{
    pretty_known_model_family, pretty_model_display_name, pretty_picker_model_name,
};

/// Short label for a named-provider model, from `[providers.<profile>.models]`
/// `name`. An explicit owner takes precedence over process-local environment
/// markers, which may belong to a different profile in a remote client.
pub(crate) fn named_profile_model_display_label(
    model_id: &str,
    owner: Option<&str>,
) -> Option<String> {
    let profile_ids = match owner.map(str::trim).filter(|owner| !owner.is_empty()) {
        Some(owner) => vec![owner.to_string()],
        None => crate::provider::active_named_profile_ids(),
    };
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
/// never fight over the text. Label lookup goes through the shared provider
/// helper so every field alias the config accepts is honored.
fn configured_model_display_label(model: &str, provider: Option<&str>) -> Option<String> {
    let model = model.trim();
    if model.is_empty() {
        return None;
    }
    let profiles = &crate::config::config().providers;
    let owner = provider.map(str::trim).filter(|label| !label.is_empty());
    let matching_profile = owner.and_then(|owner| {
        profiles
            .keys()
            .find(|id| id.eq_ignore_ascii_case(owner))
            .or_else(|| {
                profiles.keys().find(|id| {
                    profiles.get(*id).is_some_and(|profile| {
                        profile
                            .display_name
                            .as_deref()
                            .is_some_and(|name| name.eq_ignore_ascii_case(owner))
                    })
                })
            })
    });
    if let Some(profile_id) = matching_profile {
        if let Some(label) = named_profile_model_display_label(model, Some(profile_id)) {
            return Some(label);
        }
        let bare = model.strip_prefix(&format!("{profile_id}:"))?;
        return crate::provider::named_profile_model_label(profile_id, bare);
    }

    // Agent overrides may spell the profile against the model
    // (`llmg-coding:together_ai/...`), so resolve that owner before consulting
    // process-local active-profile markers.
    if let Some(label) = profiles.keys().find_map(|profile_id| {
        let bare = model.strip_prefix(&format!("{profile_id}:"))?;
        crate::provider::named_profile_model_label(profile_id, bare)
    }) {
        return Some(label);
    }
    named_profile_model_display_label(model, None)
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
