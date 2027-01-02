use super::BedrockProvider;
use std::collections::HashMap;

impl BedrockProvider {
    fn inference_profile_priority(profile_id: &str) -> u8 {
        let id = profile_id.trim().to_ascii_lowercase();
        if Self::is_default_model_eligible(&id, Self::configured_region().as_deref()) {
            return 0;
        }
        if id.starts_with("us.") || id.starts_with("eu.") || id.starts_with("apac.") {
            1
        } else if id.starts_with("global.") {
            2
        } else {
            3
        }
    }

    pub(super) fn insert_preferred_profile_route(
        routes: &mut HashMap<String, String>,
        foundation_model: &str,
        profile_id: &str,
    ) {
        let foundation_model = foundation_model.trim();
        let profile_id = profile_id.trim();
        if foundation_model.is_empty() || profile_id.is_empty() {
            return;
        }
        let should_replace = routes
            .get(foundation_model)
            .map(|current| {
                Self::inference_profile_priority(profile_id)
                    < Self::inference_profile_priority(current)
            })
            .unwrap_or(true);
        if should_replace {
            routes.insert(foundation_model.to_string(), profile_id.to_string());
        }
    }

    pub(super) fn merge_profile_routes_from_profile_ids(
        routes: &mut HashMap<String, String>,
        profiles: impl IntoIterator<Item = impl AsRef<str>>,
    ) {
        for profile in profiles {
            let profile = profile.as_ref().trim();
            let Some(foundation_model) = Self::foundation_model_id_from_profile_id(profile) else {
                continue;
            };
            let profile_id =
                Self::inference_profile_id_from_arn(profile).unwrap_or_else(|| profile.to_string());
            Self::insert_preferred_profile_route(routes, &foundation_model, &profile_id);
        }
    }

    pub(super) fn profile_route_for_model(&self, model: &str) -> Option<String> {
        let model = model.trim();
        // Explicit profiles and ARNs are already routes. Resolve bare Opus IDs
        // against the SDK region, never a cached global or foreign profile.
        if model.is_empty()
            || model.starts_with("arn:")
            || Self::foundation_model_id_from_profile_id(model).is_some()
            || Self::is_adaptive_opus(model)
        {
            return None;
        }

        if let Ok(routes) = self.inference_profile_routes.read()
            && let Some(route) = routes.get(model).cloned()
        {
            return Some(route);
        }

        if let Ok(profiles) = self.fetched_inference_profiles.read() {
            let mut derived = HashMap::new();
            Self::merge_profile_routes_from_profile_ids(&mut derived, profiles.iter());
            if let Some(route) = derived.get(model).cloned() {
                return Some(route);
            }
        }

        None
    }
}
