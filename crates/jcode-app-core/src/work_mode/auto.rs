//! Deterministic, quality-first Auto Mode decision engine, cost/performance
//! estimator, dynamic mode switching, and checkpoint re-evaluator.
//!
//! Strictly avoids fabricating prices, quotas, success rates, or progress.
//! All estimates are explicitly tagged with their `EstimationBasis`
//! (`measured`, `mixed`, or `heuristic`).

use super::{State, quota, routing};
use crate::config::{WorkDirect, WorkMode, WorkModeConfig, WorkProfile, WorkRouting};
use anyhow::{ensure, Result};
use jcode_provider_core::{ModelRoute, RouteCostConfidence};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const MAX_AUTO_SWITCHES_PER_RUN: usize = 4;
const MIN_SWITCH_HYSTERESIS: f64 = 0.08;
const MIN_DELEGATION_BUDGET_TOKENS: u64 = 1_500;
const CONTEXT_TRANSFER_TOKENS_PER_WORKER: u64 = 550;
const WORKER_INIT_TOKENS: u64 = 300;
const LEAD_REVIEW_TOKENS_PER_WORKER: u64 = 350;
const LEAD_INTEGRATION_TOKENS_PER_WORKER: u64 = 200;
const TEAM_COORDINATION_TOKENS_PER_MEMBER: u64 = 1_100;
const DEFAULT_STEP_LATENCY_MS: u64 = 2_400;
const WORKER_INIT_LATENCY_MS: u64 = 300;
const REVIEW_LATENCY_MS: u64 = 500;
const TEAM_COORDINATION_LATENCY_MS: u64 = 900;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoExecutionMode {
    Single,
    Multi,
    Team,
}

impl AutoExecutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Multi => "multi",
            Self::Team => "team",
        }
    }
}

impl std::fmt::Display for AutoExecutionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoCheckpoint {
    InitialAssessment,
    DecompositionCompleted,
    UnexpectedComplexity,
    WorkerFailure,
    QuotaExhaustion,
    TaskCompletion,
    FailedVerification,
    ScopeChange,
}

impl AutoCheckpoint {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InitialAssessment => "initial_assessment",
            Self::DecompositionCompleted => "decomposition_completed",
            Self::UnexpectedComplexity => "unexpected_complexity",
            Self::WorkerFailure => "worker_failure",
            Self::QuotaExhaustion => "quota_exhaustion",
            Self::TaskCompletion => "task_completion",
            Self::FailedVerification => "failed_verification",
            Self::ScopeChange => "scope_change",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EstimationBasis {
    Measured,
    Mixed,
    Heuristic,
}

impl EstimationBasis {
    #[allow(dead_code)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Measured => "measured",
            Self::Mixed => "mixed",
            Self::Heuristic => "heuristic",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskAssessment {
    pub complexity: u8,
    #[serde(default)]
    pub subtasks: usize,
    #[serde(default)]
    pub independent_subtasks: usize,
    #[serde(default)]
    pub coupled: bool,
    #[serde(default = "default_one")]
    pub subsystems: usize,
    #[serde(default)]
    pub specialist_roles_needed: bool,
    #[serde(default)]
    pub estimated_input_tokens: Option<u64>,
    #[serde(default)]
    pub estimated_output_tokens: Option<u64>,
    #[serde(default)]
    pub security_sensitive: bool,
    #[serde(default)]
    pub remaining_work_small: bool,
    #[serde(default)]
    pub requires_swarm_coordination: bool,
    #[serde(default)]
    pub summary: Option<String>,
}

fn default_one() -> usize {
    1
}

impl Default for TaskAssessment {
    fn default() -> Self {
        Self {
            complexity: 1,
            subtasks: 1,
            independent_subtasks: 0,
            coupled: false,
            subsystems: 1,
            specialist_roles_needed: false,
            estimated_input_tokens: None,
            estimated_output_tokens: None,
            security_sensitive: false,
            remaining_work_small: false,
            requires_swarm_coordination: false,
            summary: None,
        }
    }
}

impl TaskAssessment {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=4).contains(&self.complexity),
            "Assessment complexity must be 1 (trivial) to 4 (critical)"
        );
        ensure!(self.subtasks <= 24, "Assessment subtasks cannot exceed 24");
        ensure!(
            self.independent_subtasks <= self.subtasks.max(24),
            "Independent subtasks cannot exceed 24"
        );
        ensure!(
            (1..=12).contains(&self.subsystems),
            "Assessment subsystems must be between 1 and 12"
        );
        if let Some(summary) = &self.summary {
            ensure!(summary.len() <= 500, "Assessment summary is too long");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModeCostEstimate {
    pub mode: AutoExecutionMode,
    pub eligible: bool,
    pub rejection_reason: Option<String>,
    pub recommended_workers: usize,
    pub estimated_total_tokens: u64,
    pub estimated_overhead_tokens: u64,
    pub estimated_cost_micros: Option<u64>,
    pub estimated_time_ms: u64,
    pub basis: EstimationBasis,
    pub utility_score: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeTransition {
    pub from: AutoExecutionMode,
    pub to: AutoExecutionMode,
    pub checkpoint: AutoCheckpoint,
    pub reason: String,
    pub preserved_tasks: usize,
    pub preserved_gates: usize,
    pub timestamp_unix_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoDecision {
    pub selected_mode: AutoExecutionMode,
    pub recommended_workers: usize,
    pub reason: String,
    pub checkpoint: AutoCheckpoint,
    pub candidates: Vec<ModeCostEstimate>,
    pub estimation_basis: EstimationBasis,
    pub estimated_cost_micros: Option<u64>,
    pub estimated_time_ms: u64,
    pub known_quota_summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoState {
    pub enabled: bool,
    pub selected_mode: AutoExecutionMode,
    pub recommended_workers: usize,
    pub selection_reason: String,
    pub estimation_basis: EstimationBasis,
    pub estimated_cost_micros: Option<u64>,
    pub estimated_time_ms: u64,
    pub known_quota_summary: String,
    pub last_checkpoint: AutoCheckpoint,
    #[serde(default)]
    pub assessment: Option<TaskAssessment>,
    #[serde(default)]
    pub candidates: Vec<ModeCostEstimate>,
    #[serde(default)]
    pub transitions: Vec<ModeTransition>,
    #[serde(default)]
    pub switch_count: usize,
    #[serde(default)]
    pub swarm_supported: bool,
}

impl Default for AutoState {
    fn default() -> Self {
        Self {
            enabled: false,
            selected_mode: AutoExecutionMode::Single,
            recommended_workers: 0,
            selection_reason: "Initial conservative single-agent execution".into(),
            estimation_basis: EstimationBasis::Heuristic,
            estimated_cost_micros: None,
            estimated_time_ms: DEFAULT_STEP_LATENCY_MS,
            known_quota_summary: "unknown (conservatively bounded)".into(),
            last_checkpoint: AutoCheckpoint::InitialAssessment,
            assessment: None,
            candidates: Vec::new(),
            transitions: Vec::new(),
            switch_count: 0,
            swarm_supported: false,
        }
    }
}

/// Discover all eligible, billing-authorized, non-blocked Worker routes for
/// Auto Mode without ever activating unauthorized paid APIs.
pub(super) fn discover_eligible_workers(
    config: &WorkModeConfig,
    routes: &[ModelRoute],
    lead: &ModelRoute,
    state: &State,
    _now: u64,
) -> Vec<ModelRoute> {
    if config.direct != WorkDirect::Adaptive || config.max_workers == 0 {
        return Vec::new();
    }
    if config.routing == WorkRouting::Manual && config.worker_pool.is_empty() {
        return Vec::new();
    }
    routing::fallback_worker_candidates(
        config,
        routes,
        lead,
        state,
        &[],
        2,
        None,
    )
}

pub(super) fn summarize_known_quotas(state: &State, routes: &[ModelRoute], now: u64) -> String {
    let active_shared_blocked = state
        .shared_quotas
        .values()
        .filter(|sq| sq.exhausted || sq.cooldown_until_unix_secs.is_some_and(|u| u > now))
        .count();
    let total_shared = state.shared_quotas.len();
    let blocked_models = routes
        .iter()
        .filter(|r| quota::is_route_blocked(state, r, now).is_some())
        .count();
    let healthy_observed = state
        .model_health
        .values()
        .filter(|mh| mh.success_count > 0 && mh.available)
        .count();

    if total_shared == 0 && state.limited_routes.is_empty() && healthy_observed == 0 {
        "unknown (conservatively bounded)".to_string()
    } else if active_shared_blocked > 0 || blocked_models > 0 {
        format!(
            "{} blocked/cooldown, {} healthy observed",
            blocked_models.max(active_shared_blocked),
            healthy_observed
        )
    } else {
        format!("{healthy_observed} observed healthy; remaining quota unmeasured")
    }
}

fn route_known_cost_micros(route: &ModelRoute, input_tokens: u64, output_tokens: u64) -> Option<u64> {
    let cost = route.cheapness.as_ref()?;
    if !matches!(cost.confidence, RouteCostConfidence::Exact | RouteCostConfidence::High) {
        return None;
    }
    if routing::is_free(route) || routing::is_subscription(route) {
        return Some(0);
    }
    let in_rate = cost.input_price_per_mtok_micros?;
    let out_rate = cost.output_price_per_mtok_micros?;
    let in_micros = input_tokens.saturating_mul(in_rate) / 1_000_000;
    let out_micros = output_tokens.saturating_mul(out_rate) / 1_000_000;
    Some(in_micros.saturating_add(out_micros))
}

fn observed_latency_ms(state: &State, route: &ModelRoute) -> (u64, bool) {
    let sel = routing::selector(route);
    if let Some(avg) = state.model_health.get(&sel).and_then(|h| h.avg_latency_ms()) {
        (avg.max(200), true)
    } else {
        (DEFAULT_STEP_LATENCY_MS, false)
    }
}

fn route_failure_multiplier(state: &State, route: &ModelRoute) -> f64 {
    let sel = routing::selector(route);
    match state.model_health.get(&sel) {
        Some(h) if h.failure_count > 0 => {
            let total = h.success_count + h.failure_count;
            if total == 0 {
                1.0
            } else {
                let fail_rate = h.failure_count as f64 / total as f64;
                1.0 + fail_rate.min(0.75)
            }
        }
        _ => 1.0,
    }
}

fn profile_weights(profile: WorkProfile) -> (f64, f64, f64, f64) {
    // (quality_weight, speed_weight, token_cost_weight, safety_bonus_weight)
    match profile {
        WorkProfile::Economy => (0.30, 0.20, 0.45, 0.05),
        WorkProfile::Balanced => (0.45, 0.25, 0.22, 0.08),
        WorkProfile::Quality => (0.65, 0.15, 0.08, 0.12),
    }
}

fn estimate_base_tokens(assessment: &TaskAssessment) -> (u64, u64, bool) {
    match (assessment.estimated_input_tokens, assessment.estimated_output_tokens) {
        (Some(inp), Some(out)) => (inp.max(200), out.max(100), true),
        _ => {
            let subtasks = assessment.subtasks.max(1) as u64;
            let complexity_mult = match assessment.complexity {
                1 => 1,
                2 => 2,
                3 => 4,
                _ => 6,
            };
            let inp = 1_200 * subtasks * complexity_mult;
            let out = 450 * subtasks * complexity_mult;
            (inp, out, false)
        }
    }
}

pub(super) fn evaluate_decision(
    config: &WorkModeConfig,
    routes: &[ModelRoute],
    lead: &ModelRoute,
    state: &State,
    assessment: &TaskAssessment,
    checkpoint: AutoCheckpoint,
    swarm_supported: bool,
    now: u64,
) -> AutoDecision {
    let workers = discover_eligible_workers(config, routes, lead, state, now);
    let (base_in, base_out, tokens_measured) = estimate_base_tokens(assessment);
    let base_total = base_in.saturating_add(base_out);
    let (lead_step_ms, lead_lat_measured) = observed_latency_ms(state, lead);
    let quota_summary = summarize_known_quotas(state, routes, now);
    let (w_quality, w_speed, w_cost, w_safety) = profile_weights(config.profile);

    // 1. Evaluate Single Mode
    let single_steps = assessment.subtasks.max(1) as u64;
    let single_time_ms = lead_step_ms.saturating_mul(single_steps);
    let single_cost = route_known_cost_micros(lead, base_in, base_out);
    let single_basis = match (single_cost.is_some(), lead_lat_measured && tokens_measured) {
        (true, true) => EstimationBasis::Measured,
        (true, false) | (false, true) => EstimationBasis::Mixed,
        (false, false) => EstimationBasis::Heuristic,
    };

    // Single quality: high on small/coupled/sequential work; lower on multi-part independent work
    // where parallel bounded scopes + separate Lead review catch more issues.
    let single_quality = if assessment.complexity == 1
        || assessment.independent_subtasks < 2
        || assessment.coupled
        || assessment.remaining_work_small
    {
        0.92
    } else if assessment.subsystems >= 3 && assessment.independent_subtasks >= 3 {
        0.62
    } else {
        0.74
    };

    // 2. Evaluate Multi Mode
    let effective_independent = if assessment.independent_subtasks > 0 {
        assessment.independent_subtasks
    } else if assessment.subtasks >= 2 && !assessment.coupled {
        assessment.subtasks
    } else {
        0
    };
    let multi_workers = if workers.is_empty() || effective_independent < 2 {
        0
    } else {
        effective_independent.min(workers.len()).min(config.max_workers).max(1)
    };
    let multi_rejection = if config.direct != WorkDirect::Adaptive || config.max_workers == 0 {
        Some("Worker delegation is disabled in config".to_string())
    } else if workers.is_empty() {
        Some("No healthy billing-authorized Worker routes available".to_string())
    } else if config.max_worker_tokens.is_some_and(|cap| cap < MIN_DELEGATION_BUDGET_TOKENS) {
        Some("Worker token budget is below minimum delegation overhead".to_string())
    } else if effective_independent < 2 || assessment.coupled || assessment.remaining_work_small || assessment.complexity == 1 && effective_independent < 3 {
        Some("Task has fewer than 2 independent subtasks, is trivial, or is tightly coupled; Single avoids delegation overhead".to_string())
    } else {
        None
    };

    let multi_est = if let Some(reason) = multi_rejection {
        ModeCostEstimate {
            mode: AutoExecutionMode::Multi,
            eligible: false,
            rejection_reason: Some(reason),
            recommended_workers: 0,
            estimated_total_tokens: base_total,
            estimated_overhead_tokens: 0,
            estimated_cost_micros: None,
            estimated_time_ms: single_time_ms,
            basis: EstimationBasis::Heuristic,
            utility_score: f64::NEG_INFINITY,
        }
    } else {
        let active_routes = &workers[..multi_workers.min(workers.len())];
        let mut overhead = (multi_workers as u64)
            .saturating_mul(CONTEXT_TRANSFER_TOKENS_PER_WORKER + WORKER_INIT_TOKENS + LEAD_REVIEW_TOKENS_PER_WORKER + LEAD_INTEGRATION_TOKENS_PER_WORKER);
        let avg_fail_mult: f64 = active_routes
            .iter()
            .map(|r| route_failure_multiplier(state, r))
            .sum::<f64>()
            / (active_routes.len().max(1) as f64);
        overhead = ((overhead as f64) * avg_fail_mult).round() as u64;
        let total_tokens = base_total.saturating_add(overhead);

        let per_worker_in = base_in / (multi_workers as u64).max(1) + CONTEXT_TRANSFER_TOKENS_PER_WORKER;
        let per_worker_out = base_out / (multi_workers as u64).max(1) + WORKER_INIT_TOKENS;
        let worker_cost_known = active_routes
            .iter()
            .map(|r| route_known_cost_micros(r, per_worker_in, per_worker_out))
            .collect::<Option<Vec<_>>>();
        let lead_review_cost = route_known_cost_micros(
            lead,
            (multi_workers as u64) * LEAD_REVIEW_TOKENS_PER_WORKER,
            (multi_workers as u64) * LEAD_INTEGRATION_TOKENS_PER_WORKER,
        );
        let multi_cost = match (worker_cost_known, lead_review_cost) {
            (Some(costs), Some(lc)) => Some(costs.into_iter().sum::<u64>().saturating_add(lc)),
            _ => None,
        };

        let mut any_lat_measured = lead_lat_measured;
        let max_worker_ms = active_routes
            .iter()
            .map(|r| {
                let (ms, m) = observed_latency_ms(state, r);
                any_lat_measured |= m;
                ms
            })
            .max()
            .unwrap_or(DEFAULT_STEP_LATENCY_MS);
        let waves = effective_independent.div_ceil(multi_workers.max(1) + if config.direct == WorkDirect::Adaptive { 1 } else { 0 }) as u64;
        let multi_time_ms = WORKER_INIT_LATENCY_MS
            + max_worker_ms.saturating_mul(waves)
            + REVIEW_LATENCY_MS;

        let basis = match (multi_cost.is_some(), any_lat_measured && tokens_measured) {
            (true, true) => EstimationBasis::Measured,
            (true, false) | (false, true) => EstimationBasis::Mixed,
            (false, false) => EstimationBasis::Heuristic,
        };
        let multi_quality = if assessment.security_sensitive {
            0.94
        } else if assessment.subsystems >= 3 {
            0.88
        } else if assessment.complexity >= 2 {
            0.91
        } else {
            0.84
        };
        let speed_score = (single_time_ms.min(multi_time_ms) as f64 / multi_time_ms.max(1) as f64)
            * ((single_time_ms as f64) / (multi_time_ms.max(1) as f64)).clamp(0.4, 1.0);
        let speed_score = speed_score.clamp(0.25, 1.0);
        let token_ratio = (base_total.max(1) as f64) / (total_tokens.max(1) as f64);
        let cost_score = match multi_cost {
            Some(0) => 1.0,
            Some(mc) => {
                let ref_cost = single_cost.unwrap_or(mc).max(1) as f64;
                ((ref_cost / (mc.max(1) as f64)) * 0.7 + token_ratio * 0.3).clamp(0.15, 1.0)
            }
            None => token_ratio.clamp(0.30, 0.92),
        };
        let safety_score = if assessment.security_sensitive { 0.90 } else { 0.85 };
        let utility = w_quality * multi_quality + w_speed * speed_score + w_cost * cost_score + w_safety * safety_score;

        ModeCostEstimate {
            mode: AutoExecutionMode::Multi,
            eligible: true,
            rejection_reason: None,
            recommended_workers: multi_workers,
            estimated_total_tokens: total_tokens,
            estimated_overhead_tokens: overhead,
            estimated_cost_micros: multi_cost,
            estimated_time_ms: multi_time_ms,
            basis,
            utility_score: utility,
        }
    };

    // 3. Evaluate Team Mode (justified only for >=3 distinct subsystems or explicit multi-subsystem specialization)
    let team_justified = assessment.subsystems >= 3
        || (assessment.requires_swarm_coordination && assessment.subsystems >= 2)
        || (assessment.specialist_roles_needed && assessment.subsystems >= 3 && effective_independent >= 3);
    let team_workers = if !swarm_supported || workers.is_empty() || !team_justified || config.max_workers < 2 {
        0
    } else {
        assessment.subsystems.min(workers.len()).min(config.max_workers).max(2)
    };
    let team_rejection = if !swarm_supported {
        Some("Swarm sessions are not supported in this runtime; Multi covers parallel work".to_string())
    } else if config.max_workers < 2 {
        Some("max_workers < 2; Team requires at least 2 concurrent lanes".to_string())
    } else if workers.is_empty() {
        Some("No healthy billing-authorized Worker routes available".to_string())
    } else if !team_justified {
        Some("Fewer than 3 subsystems; Single or Multi has lower coordination overhead than Team".to_string())
    } else if config.max_worker_tokens.is_some_and(|cap| cap < MIN_DELEGATION_BUDGET_TOKENS * 2) {
        Some("Worker token budget too tight for Team coordination overhead".to_string())
    } else {
        None
    };

    let team_est = if let Some(reason) = team_rejection {
        ModeCostEstimate {
            mode: AutoExecutionMode::Team,
            eligible: false,
            rejection_reason: Some(reason),
            recommended_workers: 0,
            estimated_total_tokens: base_total,
            estimated_overhead_tokens: 0,
            estimated_cost_micros: None,
            estimated_time_ms: single_time_ms,
            basis: EstimationBasis::Heuristic,
            utility_score: f64::NEG_INFINITY,
        }
    } else {
        let overhead = (team_workers as u64).saturating_mul(TEAM_COORDINATION_TOKENS_PER_MEMBER + CONTEXT_TRANSFER_TOKENS_PER_WORKER);
        let total_tokens = base_total.saturating_add(overhead);
        let active_routes = &workers[..team_workers.min(workers.len())];
        let per_member_in = base_in / (team_workers as u64).max(1) + CONTEXT_TRANSFER_TOKENS_PER_WORKER;
        let per_member_out = base_out / (team_workers as u64).max(1) + WORKER_INIT_TOKENS;
        let team_cost = active_routes
            .iter()
            .map(|r| route_known_cost_micros(r, per_member_in, per_member_out))
            .collect::<Option<Vec<_>>>()
            .map(|costs| costs.into_iter().sum::<u64>());
        let waves = assessment.subsystems.div_ceil(team_workers.max(1)) as u64;
        let team_time_ms = TEAM_COORDINATION_LATENCY_MS + lead_step_ms.saturating_mul(waves);
        let team_quality = if assessment.subsystems >= 3 && (assessment.complexity >= 3 || assessment.specialist_roles_needed) {
            0.98
        } else {
            0.91
        };
        let speed_score = ((single_time_ms as f64) / (team_time_ms.max(1) as f64)).clamp(0.25, 1.0);
        let token_ratio = (base_total.max(1) as f64) / (total_tokens.max(1) as f64);
        let cost_score = match team_cost {
            Some(0) => 0.95,
            Some(tc) => {
                let ref_cost = single_cost.unwrap_or(tc).max(1) as f64;
                ((ref_cost / (tc.max(1) as f64)) * 0.75 + token_ratio * 0.25).clamp(0.15, 1.0)
            }
            None => token_ratio.clamp(0.25, 0.88),
        };
        let safety_score = if assessment.subsystems >= 3 { 0.92 } else { 0.85 };
        let utility = w_quality * team_quality + w_speed * speed_score + w_cost * cost_score + w_safety * safety_score;
        ModeCostEstimate {
            mode: AutoExecutionMode::Team,
            eligible: true,
            rejection_reason: None,
            recommended_workers: team_workers,
            estimated_total_tokens: total_tokens,
            estimated_overhead_tokens: overhead,
            estimated_cost_micros: team_cost,
            estimated_time_ms: team_time_ms,
            basis: if team_cost.is_some() && tokens_measured { EstimationBasis::Mixed } else { EstimationBasis::Heuristic },
            utility_score: utility,
        }
    };

    // Final Single utility score using the exact same fastest-time baseline
    let fastest_ms = [
        Some(single_time_ms),
        multi_est.eligible.then_some(multi_est.estimated_time_ms),
        team_est.eligible.then_some(team_est.estimated_time_ms),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(single_time_ms)
    .max(1);
    let single_speed_score = ((fastest_ms as f64) / (single_time_ms.max(1) as f64)).clamp(0.2, 1.0);
    let single_cost_score = match single_cost {
        Some(0) => 1.0,
        Some(_) => 0.90,
        None => 0.88,
    };
    let single_utility = w_quality * single_quality + w_speed * single_speed_score + w_cost * single_cost_score + w_safety * 0.85;
    let single_est = ModeCostEstimate {
        mode: AutoExecutionMode::Single,
        eligible: true,
        rejection_reason: None,
        recommended_workers: 0,
        estimated_total_tokens: base_total,
        estimated_overhead_tokens: 0,
        estimated_cost_micros: single_cost,
        estimated_time_ms: single_time_ms,
        basis: single_basis,
        utility_score: single_utility,
    };

    let candidates = vec![single_est.clone(), multi_est.clone(), team_est.clone()];
    let best = candidates
        .iter()
        .filter(|c| c.eligible)
        .max_by(|a, b| a.utility_score.partial_cmp(&b.utility_score).unwrap_or(std::cmp::Ordering::Equal))
        .cloned()
        .unwrap_or(single_est);

    let reason = match best.mode {
        AutoExecutionMode::Single => {
            if workers.is_empty() {
                "Single: no healthy eligible Worker routes; executing directly as Lead".to_string()
            } else if assessment.remaining_work_small {
                "Single: remaining work is small; direct Lead completion avoids worker overhead".to_string()
            } else if assessment.coupled {
                "Single: subtasks are tightly coupled; sequential Lead execution avoids conflict overhead".to_string()
            } else {
                format!(
                    "Single: {} task (complexity {}); direct Lead avoids ~{} overhead tokens",
                    if effective_independent < 2 { "self-contained" } else { "small" },
                    assessment.complexity,
                    multi_est.estimated_overhead_tokens.max(1_500)
                )
            }
        }
        AutoExecutionMode::Multi => format!(
            "Multi ({} worker{}): {} independent subtasks; parallel execution outweighs ~{} overhead tokens",
            best.recommended_workers,
            if best.recommended_workers == 1 { "" } else { "s" },
            effective_independent,
            best.estimated_overhead_tokens
        ),
        AutoExecutionMode::Team => format!(
            "Team ({} roles): {} subsystems require specialized cross-subsystem coordination",
            best.recommended_workers,
            assessment.subsystems
        ),
    };

    AutoDecision {
        selected_mode: best.mode,
        recommended_workers: best.recommended_workers,
        reason,
        checkpoint,
        candidates,
        estimation_basis: best.basis,
        estimated_cost_micros: best.estimated_cost_micros,
        estimated_time_ms: best.estimated_time_ms,
        known_quota_summary: quota_summary,
    }
}

/// Apply a checkpoint evaluation to `AutoState`, preserving completed tasks,
/// modified files, dependencies, and gates, while enforcing anti-oscillation
/// hysteresis and cooldown guards.
pub(super) fn apply_checkpoint(
    config: &WorkModeConfig,
    routes: &[ModelRoute],
    lead: &ModelRoute,
    state: &mut State,
    assessment: Option<TaskAssessment>,
    checkpoint: AutoCheckpoint,
    swarm_supported: bool,
    now: u64,
) -> Option<ModeTransition> {
    if config.mode != WorkMode::Auto {
        return None;
    }
    if let Some(a) = assessment {
        state.auto_state.assessment = Some(a);
    }
    let effective_assessment = state.auto_state.assessment.clone().unwrap_or_else(|| infer_assessment_from_state(state));
    let decision = evaluate_decision(
        config,
        routes,
        lead,
        state,
        &effective_assessment,
        checkpoint,
        swarm_supported,
        now,
    );

    let prev = state.auto_state.selected_mode;
    let emergency = matches!(
        checkpoint,
        AutoCheckpoint::WorkerFailure | AutoCheckpoint::QuotaExhaustion
    ) && !decision
        .candidates
        .iter()
        .any(|c| c.mode == prev && c.eligible);

    let should_switch = if prev == decision.selected_mode {
        false
    } else if emergency {
        true
    } else if !config.dynamic_switching || state.auto_state.switch_count >= MAX_AUTO_SWITCHES_PER_RUN {
        false
    } else {
        let prev_score = decision
            .candidates
            .iter()
            .find(|c| c.mode == prev && c.eligible)
            .map_or(f64::NEG_INFINITY, |c| c.utility_score);
        let next_score = decision
            .candidates
            .iter()
            .find(|c| c.mode == decision.selected_mode)
            .map_or(f64::NEG_INFINITY, |c| c.utility_score);
        // Prevent immediate ping-pong back to the previous mode unless benefit is decisive
        let immediate_ping_pong = state
            .auto_state
            .transitions
            .last()
            .is_some_and(|t| t.from == decision.selected_mode && t.to == prev);
        let threshold = if immediate_ping_pong {
            MIN_SWITCH_HYSTERESIS * 2.0
        } else {
            MIN_SWITCH_HYSTERESIS
        };
        next_score - prev_score >= threshold
    };

    state.auto_state.enabled = true;
    state.auto_state.swarm_supported = swarm_supported;
    state.auto_state.last_checkpoint = checkpoint;
    state.auto_state.candidates = decision.candidates;
    state.auto_state.known_quota_summary = decision.known_quota_summary;

    if should_switch {
        let preserved_tasks = state.tasks.len();
        let preserved_gates = state.gates.len();
        let transition = ModeTransition {
            from: prev,
            to: decision.selected_mode,
            checkpoint,
            reason: decision.reason.clone(),
            preserved_tasks,
            preserved_gates,
            timestamp_unix_secs: now,
        };
        state.auto_state.selected_mode = decision.selected_mode;
        state.auto_state.recommended_workers = decision.recommended_workers;
        state.auto_state.selection_reason = decision.reason;
        state.auto_state.estimation_basis = decision.estimation_basis;
        state.auto_state.estimated_cost_micros = decision.estimated_cost_micros;
        state.auto_state.estimated_time_ms = decision.estimated_time_ms;
        state.auto_state.switch_count += 1;
        state.auto_state.transitions.push(transition.clone());
        Some(transition)
    } else {
        if prev == decision.selected_mode {
            state.auto_state.recommended_workers = decision.recommended_workers;
            state.auto_state.selection_reason = decision.reason;
            state.auto_state.estimation_basis = decision.estimation_basis;
            state.auto_state.estimated_cost_micros = decision.estimated_cost_micros;
            state.auto_state.estimated_time_ms = decision.estimated_time_ms;
        }
        None
    }
}

/// Infer a conservative yet proactive initial task assessment from the user's
/// prompt and workspace state, without calling any extra LLM.
pub(super) fn infer_initial_assessment_from_prompt(
    prompt: Option<&str>,
    state: &State,
    eligible_workers: usize,
) -> TaskAssessment {
    if state.tasks.values().any(|t| !t.status.terminal()) {
        return infer_assessment_from_state(state);
    }
    let Some(raw) = prompt.map(str::trim).filter(|s| !s.is_empty()) else {
        return infer_assessment_from_state(state);
    };
    let lower = raw.to_ascii_lowercase();
    let line_count = raw.lines().filter(|l| !l.trim().is_empty()).count();
    let bullet_or_numbered_steps = raw
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            t.starts_with("- ")
                || t.starts_with("* ")
                || t.starts_with("## ")
                || (t.as_bytes().first().is_some_and(u8::is_ascii_digit)
                    && (t.contains(". ") || t.contains(") ")))
        })
        .count();

    let subsystem_hits = [
        ("frontend", ["frontend", "ui", "tui", "css", "react", "component"].as_slice()),
        ("backend", ["backend", "server", "api", "endpoint", "daemon"].as_slice()),
        ("database", ["database", "schema", "migration", "sql", "storage"].as_slice()),
        ("tests", ["test", "tests", "benchmark", "integration", "e2e"].as_slice()),
        ("config", ["config", "protocol", "schema", "cli", "docs"].as_slice()),
        ("security", ["security", "auth", "permission", "sandbox"].as_slice()),
    ]
    .iter()
    .filter(|(_, kws)| kws.iter().any(|kw| lower.contains(kw)))
    .count();

    let multi_part_signals = bullet_or_numbered_steps >= 2
        || subsystem_hits >= 2
        || lower.contains("across ")
        || lower.contains("multiple ")
        || lower.contains("parallel")
        || lower.contains("refactor")
        || (raw.len() >= 300 && line_count >= 4);

    let is_pure_question = (raw.ends_with('?') && raw.len() < 180 && bullet_or_numbered_steps == 0)
        || lower.starts_with("what ")
        || lower.starts_with("why ")
        || lower.starts_with("how does ")
        || lower.starts_with("explain ");

    if is_pure_question || !multi_part_signals || eligible_workers == 0 {
        return TaskAssessment {
            complexity: 1,
            subtasks: 1,
            independent_subtasks: 0,
            coupled: false,
            subsystems: 1,
            specialist_roles_needed: false,
            estimated_input_tokens: None,
            estimated_output_tokens: None,
            security_sensitive: lower.contains("security") || lower.contains("auth"),
            remaining_work_small: false,
            requires_swarm_coordination: false,
            summary: None,
        };
    }

    let est_subtasks = bullet_or_numbered_steps
        .max(subsystem_hits)
        .clamp(2, 6);
    TaskAssessment {
        complexity: if subsystem_hits >= 3 || raw.len() > 800 { 3 } else { 2 },
        subtasks: est_subtasks,
        independent_subtasks: est_subtasks,
        coupled: false,
        subsystems: subsystem_hits.clamp(1, 6),
        specialist_roles_needed: subsystem_hits >= 3,
        estimated_input_tokens: None,
        estimated_output_tokens: None,
        security_sensitive: lower.contains("security") || lower.contains("auth"),
        remaining_work_small: false,
        requires_swarm_coordination: false,
        summary: Some("Prompt indicates multi-part divisible work".into()),
    }
}

/// Produce explicit, truthful diagnostic reasons whenever zero Workers were assigned.
pub(super) fn diagnose_no_workers(
    config: &WorkModeConfig,
    routes: &[ModelRoute],
    lead: Option<&ModelRoute>,
    state: &State,
    now: u64,
) -> Vec<String> {
    if !state.tasks.is_empty() {
        return Vec::new();
    }
    let mut reasons = Vec::new();
    if config.direct != WorkDirect::Adaptive {
        reasons.push("Direct mode is lead-only (delegation disabled in config)".into());
    } else if config.max_workers == 0 {
        reasons.push("Budget restriction: max_workers is 0".into());
    } else if config.routing == WorkRouting::Manual && config.worker_pool.is_empty() {
        reasons.push("Manual routing configured with empty worker_pool".into());
    } else if config.max_worker_tokens.is_some_and(|cap| cap < MIN_DELEGATION_BUDGET_TOKENS) {
        reasons.push(format!(
            "Budget restriction: max_worker_tokens ({}) below minimum delegation overhead ({MIN_DELEGATION_BUDGET_TOKENS})",
            config.max_worker_tokens.unwrap_or(0)
        ));
    }

    if let Some(err) = &state.last_delegate_error {
        reasons.push(format!("Scheduler failure: {err}"));
    }

    let catalog_non_lead = routes.iter().filter(|r| {
        lead.is_none_or(|l| routing::selector(r) != routing::selector(l))
    });
    let available_non_lead = catalog_non_lead
        .clone()
        .filter(|r| r.available)
        .count();
    let billing_compatible = catalog_non_lead
        .clone()
        .filter(|r| routing::is_worker_candidate(r, config.billing))
        .count();
    let unblocked = catalog_non_lead
        .filter(|r| {
            routing::is_worker_candidate(r, config.billing)
                && quota::is_route_blocked(state, r, now).is_none()
        })
        .count();

    if !routes.is_empty() {
        if available_non_lead == 0 {
            reasons.push("Provider unavailable: no additional available non-lead routes in catalog".into());
        } else if billing_compatible == 0 {
            reasons.push(format!(
                "No compatible models matched billing policy '{}'",
                config.billing
            ));
        } else if unblocked == 0 {
            reasons.push("Quota exhausted on all compatible Worker routes".into());
        }
    }

    if state.auto_state.enabled
        && state.auto_state.selected_mode == AutoExecutionMode::Single
    {
        reasons.push(state.auto_state.selection_reason.clone());
    } else if reasons.is_empty() {
        if state.changed {
            reasons.push(
                "Lead completed implementation directly without calling work_mode delegate".into(),
            );
        } else {
            reasons.push("Task completed without requiring background Workers".into());
        }
    }
    reasons
}

pub(super) fn infer_assessment_from_state(state: &State) -> TaskAssessment {
    let open_tasks = state
        .tasks
        .values()
        .filter(|t| !t.status.terminal())
        .collect::<Vec<_>>();
    if open_tasks.is_empty() {
        return TaskAssessment {
            complexity: if state.changed { 2 } else { 1 },
            subtasks: 1,
            independent_subtasks: 0,
            coupled: false,
            subsystems: 1,
            specialist_roles_needed: false,
            estimated_input_tokens: None,
            estimated_output_tokens: None,
            security_sensitive: false,
            remaining_work_small: state.changed || !state.tasks.is_empty(),
            requires_swarm_coordination: false,
            summary: None,
        };
    }
    let independent = open_tasks
        .iter()
        .filter(|t| t.contract.dependencies.is_empty())
        .count();
    let max_complexity = open_tasks
        .iter()
        .map(|t| t.contract.complexity)
        .max()
        .unwrap_or(2);
    let roles: BTreeSet<&str> = open_tasks
        .iter()
        .map(|t| t.contract.role.as_str())
        .collect();
    TaskAssessment {
        complexity: max_complexity,
        subtasks: open_tasks.len(),
        independent_subtasks: independent,
        coupled: independent < 2 && open_tasks.len() > 1,
        subsystems: roles.len().clamp(1, 12),
        specialist_roles_needed: roles.len() >= 2,
        estimated_input_tokens: None,
        estimated_output_tokens: None,
        security_sensitive: false,
        remaining_work_small: open_tasks.len() == 1 && max_complexity <= 2,
        requires_swarm_coordination: false,
        summary: None,
    }
}
