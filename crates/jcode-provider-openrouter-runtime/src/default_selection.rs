use super::ModelInfo;

pub(super) fn local_profile(profile: Option<&str>) -> bool {
    matches!(profile, Some("ollama" | "lmstudio"))
}

/// Local installations have no universal model ID. An empty slot stays out
/// of the picker until a selection or this installation's catalog supplies it.
pub(super) fn placeholder_model(profile: Option<&str>) -> String {
    if local_profile(profile) {
        String::new()
    } else {
        super::DEFAULT_MODEL.to_owned()
    }
}

pub(super) fn select_promoted_default(
    profile: &str,
    current: &str,
    catalog: &[ModelInfo],
) -> Option<String> {
    let best = if matches!(profile, "openrouter" | "grok-build") {
        let ids: Vec<_> = catalog.iter().map(|model| model.id.as_str()).collect();
        jcode_base::auth::lifecycle::ranked_flagship_for_provider(profile, &ids)
    } else {
        jcode_base::provider_catalog::preferred_profile_catalog_model(profile, catalog)
    };
    // An installed model can disappear between the disk snapshot and the
    // first turn. Only pending automatic defaults reach this function.
    if best.is_none()
        && local_profile(Some(profile))
        && !current.is_empty()
        && !catalog.iter().any(|entry| entry.id == current)
    {
        return Some(String::new());
    }
    best.filter(|id| id != current)
}
