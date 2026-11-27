//! Exact catalog routes and conservative, explainable admission policy.
use anyhow::{Result, bail, ensure};
use jcode_provider_core::{ModelRoute, Provider, RouteBillingKind, RouteCostConfidence, RouteSelection, RuntimeKey};
use std::sync::Arc;

use crate::config::{WorkBilling, WorkModeConfig, WorkProfile, WorkRouting};

/// Use the runtime identity where the legacy routed spec can be ambiguous.
pub(super) fn selector(route: &ModelRoute) -> String {
    let selection = RouteSelection::from_model_route(route);
    format!("{}::{}", selection.api_method, selection.routed_model_spec())
}

pub(super) fn resolve(routes: &[ModelRoute], spec: &str, billing: WorkBilling) -> Result<ModelRoute> {
    let mut matching = routes.iter().filter(|route| {
        let selection = RouteSelection::from_model_route(route);
        selector(route) == spec || selection.routed_model_spec() == spec
    });
    let Some(route) = matching.next() else {
        bail!("No catalog route for '{spec}'. Run /work-mode routes to see authenticated routes.");
    };
    ensure!(matching.next().is_none(), "Ambiguous route '{spec}'. Use the exact selector from /work-mode routes.");
    check(route, billing)?;
    Ok(route.clone())
}

pub(super) fn check(route: &ModelRoute, billing: WorkBilling) -> Result<()> {
    ensure!(route.available, "Route {} is unavailable: {}", selector(route), route.detail);
    ensure!(matches_policy(route, billing), "Route {} is not eligible under the configured billing policy", selector(route));
    Ok(())
}

fn is_free(route: &ModelRoute) -> bool {
    route.cheapness.as_ref().is_some_and(|cost| {
        matches!(cost.confidence, RouteCostConfidence::Exact | RouteCostConfidence::High)
            && cost.billing_kind == RouteBillingKind::Metered
            && cost.input_price_per_mtok_micros == Some(0)
            && cost.output_price_per_mtok_micros == Some(0)
    })
}

fn is_subscription(route: &ModelRoute) -> bool {
    matches!(RouteSelection::from_model_route(route).runtime_key,
        RuntimeKey::JcodeSubscription | RuntimeKey::ClaudeOAuth | RuntimeKey::OpenAIOAuth)
        || route.cheapness.as_ref().is_some_and(|cost| {
            matches!(cost.billing_kind, RouteBillingKind::Subscription | RouteBillingKind::IncludedQuota)
                && matches!(cost.confidence, RouteCostConfidence::Exact | RouteCostConfidence::High)
        })
}

fn matches_policy(route: &ModelRoute, billing: WorkBilling) -> bool {
    match billing {
        WorkBilling::Authorized => true,
        WorkBilling::SubscriptionOnly => is_subscription(route),
        WorkBilling::FreeOnly => is_free(route),
    }
}

/// No catalog-wide data sharing by default. An empty pool inherits the exact
/// Lead route; a nonempty pool is an explicit authorization to share bounded
/// task context with those routes. Missing pricing is never treated as free.
pub(super) fn worker_route(
    config: &WorkModeConfig,
    routes: &[ModelRoute],
    lead: &ModelRoute,
    requested: Option<&str>,
    previous: Option<&str>,
    complexity: u8,
) -> Result<ModelRoute> {
    let configured = |route: &ModelRoute| config.worker_pool.iter().any(|entry| {
        resolve(routes, entry, config.billing).is_ok_and(|authorized| selector(&authorized) == selector(route))
    });
    if let Some(requested) = requested {
        let route = resolve(routes, requested, config.billing)?;
        ensure!(configured(&route) || (config.worker_pool.is_empty() && selector(&route) == selector(lead))
            || (config.allow_escalation && selector(&route) == selector(lead)),
            "Worker route is not in the authorized pool");
        ensure!(previous.is_none_or(|last| last == selector(&route)) || config.allow_escalation,
            "Changing a Worker's route on retry requires escalation permission");
        return Ok(route);
    }
    if let Some(previous) = previous {
        return resolve(routes, previous, config.billing);
    }
    ensure!(config.routing == WorkRouting::Automatic, "Manual worker selection requires an exact route");
    if config.worker_pool.is_empty() {
        check(lead, config.billing)?;
        return Ok(lead.clone());
    }
    let mut pool = config.worker_pool.iter().filter_map(|spec| resolve(routes, spec, config.billing).ok()).collect::<Vec<_>>();
    // No fabricated capability rankings: preserve the user's order on quality-
    // focused complex work. Otherwise prefer known affordable routes.
    if config.profile != WorkProfile::Quality || complexity < 3 {
        pool.sort_by_key(|route| {
            let known = route.cheapness.as_ref().and_then(|cost| cost.estimated_reference_cost_micros);
            (if is_free(route) { 0 } else if is_subscription(route) { 1 } else if known.is_some() { 2 } else { 3 }, known.unwrap_or(u64::MAX))
        });
    }
    pool.into_iter().next().ok_or_else(|| anyhow::anyhow!("No authorized Worker route is currently available"))
}

pub(super) fn isolated_route(provider: &dyn Provider, route: &ModelRoute, session_id: &str) -> Result<Arc<dyn Provider>> {
    let fork = provider.fork_for_work_mode();
    fork.set_session_id(session_id);
    let selection = RouteSelection::from_model_route(route);
    jcode_provider_core::with_pinned_route_sync(|| fork.set_route_selection(&selection))?;
    ensure!(!fork.handles_tools_internally(), "{} manages tools outside Jcode's execution policy. Select a compatible /work-mode route.", route.provider);
    if let Some(route) = jcode_provider_core::AuthRoute::parse(selection.api_method.split('@').next().unwrap_or(&selection.api_method)) {
        let expected = route.mode.resolved_credential();
        ensure!(fork.active_explicit_credential() == Some(expected), "Provider could not pin the requested billing route");
    }
    Ok(fork)
}
