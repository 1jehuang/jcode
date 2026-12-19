use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TurnTokenUsage {
    pub(super) prompt_tokens: Option<u64>,
    pub(super) input_tokens: u64,
    pub(super) output_tokens: u64,
    pub(super) cache_read_input_tokens: Option<u64>,
    pub(super) cache_creation_input_tokens: Option<u64>,
}

pub(super) fn turn_token_usage_after(
    messages: &[crate::session::StoredMessage],
    start_message_index: usize,
) -> Option<TurnTokenUsage> {
    let mut usage = TurnTokenUsage {
        prompt_tokens: None,
        input_tokens: 0,
        output_tokens: 0,
        cache_read_input_tokens: None,
        cache_creation_input_tokens: None,
    };
    let mut saw_usage = false;

    for message in messages.iter().skip(start_message_index) {
        if !matches!(&message.role, Role::Assistant) {
            continue;
        }
        let Some(message_usage) = message.token_usage.as_ref() else {
            continue;
        };

        saw_usage = true;
        let add = |acc: Option<u64>, v: Option<u64>| {
            v.map(|v| acc.unwrap_or(0).saturating_add(v)).or(acc)
        };
        usage.prompt_tokens = add(usage.prompt_tokens, message_usage.prompt_tokens);
        usage.input_tokens = usage
            .input_tokens
            .saturating_add(message_usage.input_tokens);
        usage.output_tokens = usage
            .output_tokens
            .saturating_add(message_usage.output_tokens);
        usage.cache_read_input_tokens = add(
            usage.cache_read_input_tokens,
            message_usage.cache_read_input_tokens,
        );
        usage.cache_creation_input_tokens = add(
            usage.cache_creation_input_tokens,
            message_usage.cache_creation_input_tokens,
        );
    }

    saw_usage.then_some(usage)
}

/// Resolve an optional session budget cap from CLI (`JCODE_MAX_TOKENS`,
/// `JCODE_MAX_COST_USD`) or active agentic-mode (`JCODE_MODE_MAX_TOKENS`,
/// `JCODE_MODE_MAX_COST_USD`) environment variables.
pub(in crate::agent) fn session_budget_cap_from_env() -> Option<jcode_swarm_core::BudgetCap> {
    let parse_u64 = |key: &str| {
        jcode_env::var(key)
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
    };
    let parse_f64 = |key: &str| {
        jcode_env::var(key)
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|&v| v.is_finite() && v > 0.0)
    };

    let cap = jcode_swarm_core::BudgetCap {
        max_tokens: parse_u64("JCODE_MAX_TOKENS").or_else(|| parse_u64("JCODE_MODE_MAX_TOKENS")),
        max_cost_usd: parse_f64("JCODE_MAX_COST_USD")
            .or_else(|| parse_f64("JCODE_MODE_MAX_COST_USD")),
        warn_at_fraction: 0.80,
    };

    if cap.is_unbounded() {
        None
    } else {
        Some(cap)
    }
}

/// Evaluate cumulative assistant token usage in a session against a `BudgetCap`.
pub(in crate::agent) fn evaluate_session_budget(
    messages: &[crate::session::StoredMessage],
    cap: jcode_swarm_core::BudgetCap,
) -> jcode_swarm_core::BudgetStatus {
    let mut tracker = jcode_swarm_core::BudgetTracker::new(cap);
    for message in messages {
        if !matches!(&message.role, Role::Assistant) {
            continue;
        }
        if let Some(usage) = message.token_usage.as_ref() {
            tracker.record(usage.input_tokens, usage.output_tokens, 0.0);
        }
    }
    tracker.status()
}
