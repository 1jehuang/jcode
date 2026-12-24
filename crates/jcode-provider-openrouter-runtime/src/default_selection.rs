use super::ModelInfo;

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
    best.filter(|id| id != current)
}
