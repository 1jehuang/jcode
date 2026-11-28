//! Exact catalog routes, dynamic discovery, and quota-aware admission policy.
use anyhow::{Result, bail, ensure};
use jcode_provider_core::{ModelRoute, Provider, RouteBillingKind, RouteCostConfidence, RouteSelection, RuntimeKey};
use std::collections::BTreeSet;
use std::sync::Arc;

use super::{State, quota};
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

pub(super) fn is_free(route: &ModelRoute) -> bool {
    route.cheapness.as_ref().is_some_and(|cost| {
        matches!(cost.confidence, RouteCostConfidence::Exact | RouteCostConfidence::High)
            && cost.billing_kind == RouteBillingKind::Metered
            && cost.input_price_per_mtok_micros == Some(0)
            && cost.output_price_per_mtok_micros == Some(0)
    })
}

pub(super) fn is_subscription(route: &ModelRoute) -> bool {
    if let Some(cost) = route.cheapness.as_ref()
        && matches!(cost.confidence, RouteCostConfidence::Exact | RouteCostConfidence::High)
    {
        return matches!(cost.billing_kind, RouteBillingKind::Subscription | RouteBillingKind::IncludedQuota);
    }
    matches!(
        RouteSelection::from_model_route(route).runtime_key,
        RuntimeKey::JcodeSubscription
            | RuntimeKey::ClaudeOAuth
            | RuntimeKey::OpenAIOAuth
            | RuntimeKey::CodeAssistOAuth
            | RuntimeKey::Antigravity
    )
}

fn matches_policy(route: &ModelRoute, billing: WorkBilling) -> bool {
    match billing {
        WorkBilling::Authorized => true,
        WorkBilling::SubscriptionOnly => is_subscription(route),
        WorkBilling::FreeOnly => is_free(route),
    }
}

fn is_non_agent_specialization(model: &str) -> bool {
    let normalized = model.trim().to_ascii_lowercase();
    if normalized.contains("[web]") {
        return true;
    }
    let base = jcode_provider_core::model_id::slash_base(&normalized);
    base.split('-').any(|token| matches!(token, "instruct" | "search" | "research"))
}

pub(super) fn is_worker_candidate(route: &ModelRoute, billing: WorkBilling) -> bool {
    if !route.available || matches!(route.api_method.as_str(), "current" | "remote-catalog") {
        return false;
    }
    if !crate::provider::is_listable_model_name(&route.model) || is_non_agent_specialization(&route.model) {
        return false;
    }
    let selection = RouteSelection::from_model_route(route);
    if selection.runtime_key == RuntimeKey::OpenRouter
        && (route.provider.trim().is_empty() || route.provider.eq_ignore_ascii_case("auto"))
    {
        return false;
    }
    matches_policy(route, billing)
}

fn in_flight_on_route(state: &State, selector: &str) -> usize {
    state
        .tasks
        .values()
        .filter(|task| task.in_flight && task.route == selector)
        .count()
}

/// Multi-factor candidate ranking based ONLY on real observable facts:
/// - Independent shared-quota status (routes from unstrained shared groups first)
/// - Historical reliability & observed execution latency in `state.model_health`
/// - Known cost (`is_free`, `is_subscription`, `estimated_reference_cost_micros`)
/// - Context window sufficiency when observed
/// - Fewer concurrent in-flight tasks on the same route for parallel distribution
/// Never invents model capability or quota data.
fn sort_candidates(
    candidates: &mut Vec<ModelRoute>,
    state: &State,
    profile: WorkProfile,
    complexity: u8,
) {
    let now = quota::now_unix_secs();
    candidates.sort_by_key(|route| {
        let sel = selector(route);
        let group = quota::shared_quota_group(route);
        let group_failures: usize = state
            .shared_quotas
            .get(&group)
            .map_or(0, |shared| if shared.cooldown_until_unix_secs.is_some_and(|u| u > now) { 1 } else { 0 });
        let health = state.model_health.get(&sel);
        let failure_count = health.map_or(0, |h| h.failure_count);
        let avg_latency = health.and_then(|h| h.avg_latency_ms()).unwrap_or(u64::MAX / 2);
        let in_flight = in_flight_on_route(state, &sel);
        let known_cost = route
            .cheapness
            .as_ref()
            .and_then(|cost| cost.estimated_reference_cost_micros);

        let cost_tier = if is_free(route) {
            0u8
        } else if is_subscription(route) {
            1u8
        } else if known_cost.is_some() {
            2u8
        } else {
            3u8
        };

        if profile == WorkProfile::Quality && complexity >= 3 {
            // Preserve user/catalog preference order among equally healthy routes,
            // only demoting routes with prior failures, strained shared groups,
            // or already-running concurrent workers when alternatives exist.
            (group_failures, failure_count, 0u8, in_flight, 0u64, 0u64)
        } else {
            (
                group_failures,
                failure_count,
                cost_tier,
                in_flight,
                known_cost.unwrap_or(u64::MAX),
                avg_latency,
            )
        }
    });
}

/// Dynamically discover all non-blocked, billing-compliant, untried Worker
/// candidates across configured pool and authenticated providers.
pub(super) fn fallback_worker_candidates(
    config: &WorkModeConfig,
    routes: &[ModelRoute],
    lead: &ModelRoute,
    state: &State,
    tried_routes: &[String],
    complexity: u8,
    min_context_tokens: Option<u64>,
) -> Vec<ModelRoute> {
    if config.routing != WorkRouting::Automatic {
        return Vec::new();
    }
    let now = quota::now_unix_secs();
    let lead_sel = selector(lead);
    let eligible = |route: &ModelRoute| {
        let sel = selector(route);
        if tried_routes.iter().any(|tried| tried == &sel) {
            return false;
        }
        if !is_worker_candidate(route, config.billing) {
            return false;
        }
        if quota::is_route_blocked(state, route, now).is_some() {
            return false;
        }
        if let Some(required) = min_context_tokens
            && let Some(health) = state.model_health.get(&sel)
            && let Some(observed_ctx) = health.observed_context_window
            && required.saturating_add(1024) > observed_ctx as u64
        {
            return false;
        }
        true
    };

    let mut ordered = Vec::new();
    let mut seen = BTreeSet::new();

    // 1. Authorized worker_pool routes first (sorted by health, shared-quota independence, cost, latency).
    let mut pool = config
        .worker_pool
        .iter()
        .filter_map(|spec| resolve(routes, spec, config.billing).ok())
        .filter(|route| eligible(route))
        .collect::<Vec<_>>();
    sort_candidates(&mut pool, state, config.profile, complexity);
    for route in pool {
        let sel = selector(&route);
        if seen.insert(sel) {
            ordered.push(route);
        }
    }

    // 2. When worker_pool is empty (dynamic discovery across all authorized
    // authenticated providers) or escalation is allowed, scan the full catalog.
    // Skip Lead itself here so if no independent healthy Worker exists, the task
    // hands off to Lead directly rather than paying Worker + Lead review on the same quota.
    if config.worker_pool.is_empty() || config.allow_escalation {
        let mut catalog = routes
            .iter()
            .filter(|route| selector(route) != lead_sel && eligible(route))
            .cloned()
            .collect::<Vec<_>>();
        sort_candidates(&mut catalog, state, config.profile, complexity);
        for route in catalog {
            let sel = selector(&route);
            if seen.insert(sel) {
                ordered.push(route);
            }
        }
    }

    ordered
}

/// Select the initial or retried Worker route.
pub(super) fn worker_route(
    config: &WorkModeConfig,
    routes: &[ModelRoute],
    lead: &ModelRoute,
    state: &State,
    requested: Option<&str>,
    previous: Option<&str>,
    complexity: u8,
) -> Result<ModelRoute> {
    let now = quota::now_unix_secs();
    let configured = |route: &ModelRoute| {
        config.worker_pool.iter().any(|entry| {
            resolve(routes, entry, config.billing)
                .is_ok_and(|authorized| selector(&authorized) == selector(route))
        })
    };
    if let Some(requested) = requested {
        let route = resolve(routes, requested, config.billing)?;
        ensure!(
            configured(&route)
                || config.worker_pool.is_empty()
                || (config.allow_escalation && selector(&route) == selector(lead)),
            "Worker route is not in the authorized pool"
        );
        if let Some(reason) = quota::is_route_blocked(state, &route, now) {
            bail!("Requested route {} is currently blocked: {reason}", selector(&route));
        }
        ensure!(
            previous.is_none_or(|last| last == selector(&route)) || config.allow_escalation,
            "Changing a Worker's route on retry requires escalation permission"
        );
        return Ok(route);
    }
    if let Some(previous) = previous {
        if let Ok(prev_route) = resolve(routes, previous, config.billing)
            && quota::is_route_blocked(state, &prev_route, now).is_none()
        {
            return Ok(prev_route);
        }
        if let Some(alt) = fallback_worker_candidates(
            config,
            routes,
            lead,
            state,
            &[previous.to_string()],
            complexity,
            None,
        )
        .into_iter()
        .next()
        {
            return Ok(alt);
        }
        bail!("Previous Worker route is blocked/exhausted and no healthy Worker route is available; complete directly as Lead");
    }
    ensure!(config.routing == WorkRouting::Automatic, "Manual worker selection requires an exact route");
    if config.worker_pool.is_empty() {
        if let Some(best) = fallback_worker_candidates(config, routes, lead, state, &[], complexity, None)
            .into_iter()
            .next()
        {
            return Ok(best);
        }
        if check(lead, config.billing).is_ok()
            && is_worker_candidate(lead, config.billing)
            && quota::is_route_blocked(state, lead, now).is_none()
        {
            return Ok(lead.clone());
        }
        bail!("No healthy non-limited Worker route is available; implement directly as Lead");
    }
    let mut pool = config
        .worker_pool
        .iter()
        .filter_map(|spec| resolve(routes, spec, config.billing).ok())
        .filter(|route| quota::is_route_blocked(state, route, now).is_none())
        .collect::<Vec<_>>();
    sort_candidates(&mut pool, state, config.profile, complexity);
    if let Some(route) = pool.into_iter().next() {
        return Ok(route);
    }
    if config.allow_escalation
        && let Some(route) = fallback_worker_candidates(config, routes, lead, state, &[], complexity, None)
            .into_iter()
            .next()
    {
        return Ok(route);
    }
    bail!("No authorized healthy Worker route is currently available")
}

/// Select an explicitly authorized, non-limited fallback Lead when the active
/// Lead hits a quota/limit exhaustion. Never shares the exhausted quota group.
pub(super) fn select_fallback_lead(
    config: &WorkModeConfig,
    routes: &[ModelRoute],
    current_lead_selector: &str,
    state: &State,
    template: &dyn Provider,
    session_id: &str,
) -> Option<(ModelRoute, Arc<dyn Provider>)> {
    let now = quota::now_unix_secs();
    let from_explicit = config
        .fallback_leads
        .iter()
        .filter_map(|spec| resolve(routes, spec, config.billing).ok())
        .filter(|route| selector(route) != current_lead_selector)
        .filter(|route| quota::is_route_blocked(state, route, now).is_none())
        .find_map(|route| {
            isolated_route(template, &route, session_id)
                .ok()
                .map(|provider| (route, provider))
        });
    if from_explicit.is_some() {
        return from_explicit;
    }
    if config.mode != crate::config::WorkMode::Auto {
        return None;
    }
    // Auto Mode owns quota recovery for the Lead: when the current Lead hits a
    // provider limit and no fallback was configured, choose an already
    // authenticated, billing-compatible catalog route. Unknown prices and
    // unauthorized providers are never invented; pinned routes that cannot be
    // constructed are skipped rather than assumed healthy.
    let mut candidates = routes
        .iter()
        .filter(|route| selector(route) != current_lead_selector)
        .filter(|route| is_worker_candidate(route, config.billing))
        .filter(|route| quota::is_route_blocked(state, route, now).is_none())
        .collect::<Vec<_>>();
    candidates.sort_by_key(|route| (auto_recovery_tier(route), selector(route)));
    candidates.into_iter().find_map(|route| {
        isolated_route(template, route, session_id)
            .ok()
            .map(|provider| (route.clone(), provider))
    })
}

/// Lower tiers are preferred for automatic Lead recovery: already-included
/// quota first, then known-price metered routes, then unknown price.
fn auto_recovery_tier(route: &ModelRoute) -> u8 {
    if is_free(route) {
        0
    } else if is_subscription(route) {
        1
    } else {
        match route
            .cheapness
            .as_ref()
            .filter(|cost| {
                matches!(
                    cost.confidence,
                    RouteCostConfidence::Exact | RouteCostConfidence::High
                )
            })
            .and_then(|cost| cost.input_price_per_mtok_micros)
        {
            Some(_) => 2,
            None => 3,
        }
    }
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
