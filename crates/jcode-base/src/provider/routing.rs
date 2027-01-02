pub(crate) fn anthropic_oauth_route_availability(model: &str) -> (bool, String) {
    if crate::auth::AuthStatus::check_fast().anthropic.oauth_state
        == crate::auth::AuthState::Expired
    {
        return (false, "Claude login expired; run /login".to_string());
    }
    if !anthropic_catalog_allows_route(model, true) {
        return (false, "not in OAuth model catalog".to_string());
    }
    if model.ends_with("[1m]") && !crate::usage::has_extra_usage() {
        (false, "requires extra usage".to_string())
    } else if model.contains("opus")
        && super::cached_anthropic_model_ids_for_scope(&super::anthropic_catalog_scope_for_route(
            true,
        ))
        .is_none()
        && !crate::auth::claude::is_max_subscription()
    {
        // Account-scoped OAuth discovery outranks the legacy plan-name
        // heuristic. Keep that heuristic only for the bundled fallback list.
        (false, "requires Max subscription".to_string())
    } else {
        (true, String::new())
    }
}

pub(crate) fn anthropic_api_key_route_availability(model: &str) -> (bool, String) {
    // Subscription extra usage is unrelated to API-key billing. The API
    // catalog and request-time access errors determine API model access.
    if anthropic_catalog_allows_route(model, false) {
        (true, String::new())
    } else {
        (false, "not in API-key model catalog".to_string())
    }
}

fn anthropic_catalog_allows_route(model: &str, oauth: bool) -> bool {
    if oauth {
        let scope = super::anthropic_catalog_scope_for_route(true);
        return super::known_anthropic_model_ids_for_scope(&scope)
            .iter()
            .any(|id| id == model);
    }
    // A model discovered under any live transport's captured scope is
    // selectable: building provider B must not redirect provider A's checks
    // to B's scope and reject A's discovered models (greptile KJSVQ). Each
    // scope keeps the bundled `anthropic_static_model_ids` fallback until a
    // fetched catalog exists for it, so a transport registering before its
    // discovery completes cannot strand even bundled models (greptile KLImi).
    let registered = super::active_anthropic_transport_catalog_scopes();
    if registered.is_empty() {
        let scope = super::anthropic_catalog_scope_for_route(false);
        return super::known_anthropic_model_ids_for_scope(&scope)
            .iter()
            .any(|id| id == model);
    }
    registered.iter().any(|scope| {
        super::known_anthropic_model_ids_for_scope(scope)
            .iter()
            .any(|id| id == model)
    })
}
