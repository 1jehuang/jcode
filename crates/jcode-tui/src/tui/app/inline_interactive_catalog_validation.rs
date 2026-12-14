use super::*;

pub(super) fn remote_catalog_text_is_safe(
    value: &str,
    max_bytes: usize,
    allow_empty: bool,
) -> bool {
    value.len() <= max_bytes
        && (allow_empty || !value.trim().is_empty())
        && !value.chars().any(char::is_control)
}

/// `provider` is the route's emitting provider label: Antigravity's official
/// ACP transport reports the generic `acp`, which is only a known method in
/// that provider's context.
pub(super) fn remote_catalog_api_method_is_safe(api_method: &str, provider: &str) -> bool {
    use crate::provider::ModelRouteApiMethod as Method;
    match Method::parse_for_provider(api_method, provider) {
        Method::Other(_) | Method::Current => false,
        Method::OpenAiCompatible {
            profile_id: Some(profile_id),
        } => {
            profile_id.len() <= 128
                && profile_id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        }
        _ => true,
    }
}

pub(super) fn remote_model_catalog_snapshot_is_safe(
    snapshot: &jcode_provider_core::ModelCatalogSnapshot,
) -> bool {
    if snapshot.available_models.len() > REMOTE_MODEL_CATALOG_MAX_ROUTES
        || snapshot.model_routes.len() > REMOTE_MODEL_CATALOG_MAX_ROUTES
    {
        return false;
    }
    if snapshot.provider_name.as_deref().is_some_and(|value| {
        !remote_catalog_text_is_safe(value, REMOTE_MODEL_CATALOG_MAX_PROVIDER_BYTES, false)
    }) || snapshot.provider_model.as_deref().is_some_and(|value| {
        !remote_catalog_text_is_safe(value, REMOTE_MODEL_CATALOG_MAX_MODEL_BYTES, false)
    }) {
        return false;
    }
    if snapshot.available_models.iter().any(|model| {
        !remote_catalog_text_is_safe(model, REMOTE_MODEL_CATALOG_MAX_MODEL_BYTES, false)
    }) {
        return false;
    }
    snapshot.model_routes.iter().all(|route| {
        remote_catalog_text_is_safe(&route.model, REMOTE_MODEL_CATALOG_MAX_MODEL_BYTES, false)
            && remote_catalog_text_is_safe(
                &route.provider,
                REMOTE_MODEL_CATALOG_MAX_PROVIDER_BYTES,
                false,
            )
            && remote_catalog_text_is_safe(
                &route.api_method,
                REMOTE_MODEL_CATALOG_MAX_PROVIDER_BYTES,
                false,
            )
            && remote_catalog_text_is_safe(
                &route.detail,
                REMOTE_MODEL_CATALOG_MAX_DETAIL_BYTES,
                true,
            )
            && remote_catalog_api_method_is_safe(&route.api_method, &route.provider)
    })
}
