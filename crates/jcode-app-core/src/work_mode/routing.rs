//! Exact catalog routes, dynamic discovery, and quota-aware admission policy.
use anyhow::{Result, bail, ensure};
use jcode_provider_core::{ModelRoute, Provider, RouteBillingKind, RouteCostConfidence, RouteSelection, RuntimeKey};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::{State, TaskStatus, quota};
use crate::config::{WorkBilling, WorkModeConfig, WorkRouting};

/// Use the runtime identity where the legacy routed spec can be ambiguous.
pub(super) fn selector(route: &ModelRoute) -> String {
    let selection = RouteSelection::from_model_route(route);
    format!("{}::{}", selection.api_method, selection.routed_model_spec())
}

pub(super) fn resolve(routes: &[ModelRoute], spec: &str, billing: WorkBilling) -> Result<ModelRoute> {
    let route = catalog_route(routes, spec)?;
    check(route, billing)?;
    Ok(route.clone())
}

pub(super) fn catalog_route<'a>(routes: &'a [ModelRoute], spec: &str) -> Result<&'a ModelRoute> {
    let mut matching = routes.iter().filter(|route| {
        let selection = RouteSelection::from_model_route(route);
        selector(route) == spec || selection.routed_model_spec() == spec
    });
    let Some(route) = matching.next() else {
        bail!("No catalog route for '{spec}'. Run /work-mode routes to see authenticated routes.");
    };
    ensure!(matching.next().is_none(), "Ambiguous route '{spec}'. Use the exact selector from /work-mode routes.");
    Ok(route)
}

pub(super) fn preserves_worker_quality(
    config: &WorkModeConfig,
    previous: &ModelRoute,
    candidate: &ModelRoute,
) -> bool {
    if previous.model == candidate.model {
        if previous.api_method == candidate.api_method && previous.provider == candidate.provider {
            return true;
        }
        let previous_method = previous.api_method_kind();
        let candidate_method = candidate.api_method_kind();
        if (previous_method.is_anthropic_credential_route() && candidate_method.is_anthropic_credential_route())
            || (previous_method.is_openai_credential_route() && candidate_method.is_openai_credential_route())
        {
            return true;
        }
    }
    let previous = selector(previous);
    let candidate = selector(candidate);
    config.worker_substitutes.iter().any(|(from, to)| from == &previous && to == &candidate)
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

/// Reference-request price for the shared workload, but only when the estimate
/// is trustworthy enough to compare routes: exact/high confidence, metered
/// billing, and both input and output rates present. Subscription and
/// included-quota plans use their amortized per-request estimate. Unknown,
/// low-confidence, or partial prices stay unranked so they never outrank a
/// route with a known price.
fn trusted_reference_cost(route: &ModelRoute) -> Option<u64> {
    let cost = route.cheapness.as_ref()?;
    if !matches!(cost.confidence, RouteCostConfidence::Exact | RouteCostConfidence::High) {
        return None;
    }
    match cost.billing_kind {
        RouteBillingKind::Metered => {
            cost.input_price_per_mtok_micros?;
            cost.output_price_per_mtok_micros?;
            cost.estimated_reference_cost_micros
        }
        RouteBillingKind::Subscription | RouteBillingKind::IncludedQuota => {
            cost.estimated_reference_cost_micros
        }
        RouteBillingKind::Unknown => None,
    }
}

/// Count Lead-accepted work for a route at the same complexity. Only integrated
/// tasks (`Completed`) are evidence of comparable quality; proposals still
/// awaiting review, failed attempts, and handoffs prove nothing about output
/// quality, so they never promote a route.
fn accepted_work_at_complexity(state: &State, sel: &str, complexity: u8) -> usize {
    state
        .tasks
        .values()
        .filter(|task| {
            task.status == TaskStatus::Completed
                && task.contract.complexity == complexity
                && task.last_attempt_route.as_deref().unwrap_or(&task.route) == sel
        })
        .count()
}

/// Doubling price bands over the reference-request cost. Routes within about
/// 2x of each other compete on capability; a route that costs roughly twice as
/// much must be clearly better to win, and the cheapest usable band wins first.
fn price_band(cost_micros: u64) -> u8 {
    let units = cost_micros / 1_000;
    if units == 0 {
        return 0;
    }
    (63 - units.leading_zeros() as u8).min(11)
}

/// Lower is cheaper. Free and already-paid subscription/included-quota routes
/// share the cheapest band because their marginal cost per request is about
/// zero. Routes without a trusted price go last.
fn cost_band(route: &ModelRoute) -> u8 {
    if is_free(route) || is_subscription(route) {
        return 0;
    }
    match trusted_reference_cost(route) {
        Some(cost) => 1 + price_band(cost),
        None => 13,
    }
}

/// Model-id tokens used by the capability heuristics.
fn model_tokens(model: &str) -> Vec<String> {
    jcode_provider_core::model_id::slash_base(model)
        .to_ascii_lowercase()
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '.')
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

/// True for models that are too small to be a dependable Worker for real
/// coding work: mini/nano/tiny/lite/small/spark variants, or a parameter count
/// under ~20B. Automatic selection never picks them; an explicit route from the
/// Lead still can.
fn is_light_model(model: &str) -> bool {
    let tokens = model_tokens(model);
    let has = |marker: &str| tokens.iter().any(|token| token == marker);
    let small_parameter = tokens.iter().any(|token| {
        token
            .strip_suffix('b')
            .and_then(|size| size.parse::<f32>().ok())
            .is_some_and(|size| size < 20.0)
    });
    small_parameter
        || ["mini", "nano", "tiny", "lite", "small", "spark"]
            .iter()
            .any(|marker| has(marker))
}

/// Capability score for automatic Worker selection; lower is better/newer.
/// jcode's curated best-first catalogs rank Claude and OpenAI models, but the
/// two lists have different lengths, so their positions are grouped into
/// coarse generation bands instead of compared one-to-one. Models from other
/// vendors stay eligible but score from 5 upward: a curated route wins an
/// otherwise equal tie, while every vendor can still win by being cheaper.
/// Within that second band a family heuristic keeps strong general models ahead
/// of fast/small ones, and the per-vendor newest generation breaks the rest.
/// Never invents vendor benchmarks.
fn capability_score(model: &str) -> u8 {
    let rank = jcode_provider_core::model_generation_rank(model);
    if rank != usize::MAX {
        return (rank / 4).min(4) as u8;
    }
    let tokens = model_tokens(model);
    let has = |marker: &str| tokens.iter().any(|token| token == marker);
    let tier = if ["pro", "opus", "fable", "ultra", "max", "flagship"]
        .iter()
        .any(|marker| has(marker))
    {
        0
    } else if ["sonnet", "sol", "terra", "chat", "codex", "coder", "instruct"]
        .iter()
        .any(|marker| has(marker))
    {
        1
    } else if has("flash") || has("haiku") || has("luna") {
        3
    } else {
        2
    };
    5 + tier
}

/// First version-like number in a model id (`gemini-3.5-pro` -> 3.5,
/// `kimi-k3` -> 3.0). Release dates and parameter counts are skipped.
fn model_version(model: &str) -> Option<f32> {
    let base = jcode_provider_core::model_id::slash_base(model).to_ascii_lowercase();
    for token in base.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '.') {
        if token.is_empty() || token.len() > 8 {
            continue;
        }
        if token.len() == 8 && token.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if token.ends_with('b') && token[..token.len() - 1].parse::<f32>().is_ok() {
            continue;
        }
        let Some(start) = token.find(|ch: char| ch.is_ascii_digit()) else {
            continue;
        };
        if let Ok(version) = token[start..].parse::<f32>() {
            return Some(version);
        }
    }
    None
}

/// Vendor bucket for "latest generation" comparisons. OpenRouter routes carry
/// the upstream vendor in the model id (`anthropic/...`), other routes use the
/// provider name.
fn vendor_key(route: &ModelRoute) -> String {
    let model = route.model.to_ascii_lowercase();
    model
        .split_once('/')
        .map(|(vendor, _)| vendor.to_string())
        .unwrap_or_else(|| route.provider.to_ascii_lowercase())
}

/// Automatic Worker ranking, economical first but never on unusable models:
/// - Independent shared-quota status and route health (unstrained, reliable
///   routes first)
/// - Price band, so the cheapest usable band wins before capability
/// - Lead-accepted work at the requested complexity (real quality evidence)
/// - Parallel load, so concurrent tasks spread across comparable routes
/// - Capability within the band (curated generation rank, then a vendor-family
///   heuristic), so a cheap band still picks the strongest model it offers
/// - The vendor's newest generation, then trusted price, then latency
/// Never invents quota data or vendor benchmarks; capability is either jcode's
/// curated rank or a documented family heuristic.
fn sort_candidates(candidates: &mut Vec<ModelRoute>, state: &State, complexity: u8) {
    let now = quota::now_unix_secs();
    let newest_by_vendor = candidates
        .iter()
        .filter_map(|route| model_version(&route.model).map(|version| (vendor_key(route), version)))
        .fold(BTreeMap::<String, f32>::new(), |mut newest, (vendor, version)| {
            newest
                .entry(vendor)
                .and_modify(|current| *current = current.max(version))
                .or_insert(version);
            newest
        });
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
        let evidence = accepted_work_at_complexity(state, &sel, complexity);
        let reference_cost = trusted_reference_cost(route).unwrap_or(u64::MAX);
        let capability = capability_score(&route.model);
        let older_than_newest = match (model_version(&route.model), newest_by_vendor.get(&vendor_key(route))) {
            (Some(version), Some(newest)) if version < *newest => 1u8,
            _ => 0u8,
        };

        (
            group_failures,
            failure_count,
            cost_band(route),
            Reverse(evidence),
            in_flight,
            capability,
            older_than_newest,
            reference_cost,
            avg_latency,
        )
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
        if is_light_model(&route.model) {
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
    sort_candidates(&mut pool, state, complexity);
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
        sort_candidates(&mut catalog, state, complexity);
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
    let previous_route = previous.and_then(|spec| catalog_route(routes, spec).ok());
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
        ensure!(
            previous.is_none()
                || previous_route.is_some_and(|last| preserves_worker_quality(config, last, &route)),
            "Worker retry requires the same model or a configured Worker substitute"
        );
        return Ok(route);
    }
    if let Some(previous) = previous {
        if let Some(prev_route) = previous_route
            && check(prev_route, config.billing).is_ok()
            && quota::is_route_blocked(state, prev_route, now).is_none()
        {
            return Ok(prev_route.clone());
        }
        if let Some(prev_route) = previous_route
            && let Some(alt) = fallback_worker_candidates(
                config,
                routes,
                lead,
                state,
                &[previous.to_string()],
                complexity,
                None,
            )
            .into_iter()
            .find(|route| preserves_worker_quality(config, prev_route, route))
        {
            return Ok(alt);
        }
        bail!("No healthy Worker route preserves the previous model's quality; complete directly as Lead");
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
        .filter(|route| !is_light_model(&route.model))
        .filter(|route| quota::is_route_blocked(state, route, now).is_none())
        .collect::<Vec<_>>();
    sort_candidates(&mut pool, state, complexity);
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
    candidates.sort_by_key(|route| {
        (
            auto_recovery_tier(route),
            capability_score(&route.model),
            selector(route),
        )
    });
    candidates.into_iter().find_map(|route| {
        isolated_route(template, route, session_id)
            .ok()
            .map(|provider| (route.clone(), provider))
    })
}

/// Lower tiers are preferred for automatic Lead recovery: free routes first,
/// then already-included subscription quota, then trusted-price metered routes,
/// then unknown price. Lead recovery is not Worker selection, so it keeps the
/// conservative "cheapest quota source" order and only uses capability to break
/// ties inside one tier.
fn auto_recovery_tier(route: &ModelRoute) -> u8 {
    if is_free(route) {
        0
    } else if is_subscription(route) {
        1
    } else if trusted_reference_cost(route).is_some() {
        2
    } else {
        3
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

#[cfg(test)]
mod tests {
    use super::*;

    fn route(model: &str, api_method: &str) -> ModelRoute {
        ModelRoute {
            model: model.into(),
            api_method: api_method.into(),
            provider: "Anthropic".into(),
            available: true,
            detail: String::new(),
            cheapness: None,
            usage: None,
        }
    }

    #[test]
    fn worker_quality_uses_exact_model_and_origin_or_directed_approval() {
        let mut config = WorkModeConfig::default();
        let original = route("claude-sonnet-4-6", "claude-oauth@primary");
        let sibling = route(&original.model, "claude-oauth@secondary");
        let api = route(&original.model, "anthropic-api-key");
        let third_party = route(&original.model, "openai-compatible:relay");
        let dated = route("claude-sonnet-4-6-20260801", &api.api_method);
        let long_context = route("claude-sonnet-4-6[1m]", &api.api_method);

        assert!(preserves_worker_quality(&config, &original, &sibling));
        assert!(preserves_worker_quality(&config, &original, &api));
        for candidate in [&third_party, &dated, &long_context] {
            assert!(!preserves_worker_quality(&config, &original, candidate));
        }
        config.worker_substitutes.push((selector(&original), selector(&third_party)));
        assert!(preserves_worker_quality(&config, &original, &third_party));
        assert!(!preserves_worker_quality(&config, &third_party, &original));
    }

    #[test]
    fn retry_uses_unavailable_catalog_route_as_quality_baseline() {
        let lead = route("claude-opus-4-6", "claude-oauth");
        let mut original = route("claude-sonnet-4-6", "claude-oauth@primary");
        original.available = false;
        let alternate = route(&original.model, "claude-oauth@secondary");
        let weaker = route("claude-haiku-4-5", &alternate.api_method);
        let config = WorkModeConfig {
            worker_pool: vec![selector(&weaker), selector(&alternate)],
            allow_escalation: true,
            ..WorkModeConfig::default()
        };
        let original_selector = selector(&original);
        let routes = [original, weaker.clone(), alternate.clone()];
        let state = State::default();
        let result = worker_route(&config, &routes, &lead, &state, None, Some(&original_selector), 2);
        assert_eq!(result.unwrap(), alternate);
        let result = worker_route(&config, &routes, &lead, &state, Some(&selector(&weaker)), Some(&original_selector), 2);
        assert!(result.unwrap_err().to_string().contains("configured Worker substitute"));
    }
}
