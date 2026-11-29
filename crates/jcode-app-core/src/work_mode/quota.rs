//! Quota, rate-limit, cooldown, and shared-account availability tracking.
use jcode_provider_core::{ModelRoute, ModelRouteApiMethod, RouteSelection, RuntimeKey};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

use super::State;
use crate::usage::{self, AccountUsageSnapshot, MultiAccountProviderKind};

pub(super) const SHORT_COOLDOWN_FALLBACK_SECS: u64 = 15;
pub(super) const DEFAULT_RATE_LIMIT_COOLDOWN_SECS: u64 = 30;
pub(super) const DEFAULT_TRANSIENT_COOLDOWN_SECS: u64 = 15;
pub(super) const MAX_COOLDOWN_CAP_SECS: u64 = 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LimitKind {
    RateLimit,
    SubscriptionQuota,
    WeeklyOrWindowLimit,
    ProviderLimit,
    AccountLimit,
    ContextWindow,
    TransientProviderFailure,
    AuthFailure,
    InsufficientCredits,
}

impl LimitKind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::RateLimit => "rate_limit",
            Self::SubscriptionQuota => "subscription_quota",
            Self::WeeklyOrWindowLimit => "weekly_or_window_limit",
            Self::ProviderLimit => "provider_limit",
            Self::AccountLimit => "account_limit",
            Self::ContextWindow => "context_window",
            Self::TransientProviderFailure => "transient_provider_failure",
            Self::AuthFailure => "auth_failure",
            Self::InsufficientCredits => "insufficient_credits",
        }
    }

    pub(super) fn is_quota_or_account_wide(self) -> bool {
        matches!(
            self,
            Self::SubscriptionQuota
                | Self::WeeklyOrWindowLimit
                | Self::AccountLimit
                | Self::InsufficientCredits
                | Self::AuthFailure
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LimitClassification {
    pub kind: LimitKind,
    pub retry_after_secs: Option<u64>,
    pub definitive_exhaustion: bool,
    pub affects_shared_quota: bool,
    pub recoverable_via_wait: bool,
    pub summary: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct SharedQuotaState {
    pub group: String,
    pub status: String,
    pub exhausted: bool,
    pub cooldown_until_unix_secs: Option<u64>,
    pub last_limit_kind: Option<LimitKind>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct ModelHealth {
    pub route: String,
    pub shared_group: String,
    pub available: bool,
    /// Only populated from actual runtime observations / errors; never fabricated.
    pub quota_status: String,
    pub cooldown_until_unix_secs: Option<u64>,
    pub last_limit_kind: Option<LimitKind>,
    pub last_error: Option<String>,
    pub failure_count: usize,
    pub success_count: usize,
    pub total_latency_ms: u64,
    pub observed_context_window: Option<usize>,
}

impl ModelHealth {
    pub(super) fn avg_latency_ms(&self) -> Option<u64> {
        (self.success_count > 0).then(|| self.total_latency_ms / self.success_count as u64)
    }
}

pub(super) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub(super) fn shared_quota_group(route: &ModelRoute) -> String {
    let selection = RouteSelection::from_model_route(route);
    let method = route.api_method.trim().to_ascii_lowercase();
    match selection.runtime_key {
        RuntimeKey::OpenRouter => "openrouter".to_string(),
        RuntimeKey::OpenAiCompatible { profile_id } => profile_id
            .as_deref()
            .map(|id| format!("openai-compatible:{}", id.to_ascii_lowercase()))
            .unwrap_or_else(|| method),
        _ => method,
    }
}

/// Read observed quota for the exact saved account without scheduling a probe.
pub(super) fn worker_quota_utilization(route: &ModelRoute) -> Option<f32> {
    let label = jcode_provider_core::oauth_account_label(&route.api_method)?;
    let provider = match route.api_method_kind() {
        ModelRouteApiMethod::ClaudeOAuth => MultiAccountProviderKind::Anthropic,
        ModelRouteApiMethod::OpenAIOAuth => MultiAccountProviderKind::OpenAI,
        _ => return None,
    };
    match usage::cached_account_usage_snapshot(provider, label) {
        Some(snapshot) => snapshot_utilization(provider, &route.model, &snapshot),
        None => usage::account_known_exhausted(provider, label).then_some(1.0),
    }
}

fn snapshot_utilization(
    provider: MultiAccountProviderKind,
    model: &str,
    snapshot: &AccountUsageSnapshot,
) -> Option<f32> {
    let now = chrono::Utc::now();
    let window_open = |reset: Option<&str>| {
        reset.is_none_or(|reset| {
            chrono::DateTime::parse_from_rfc3339(reset).is_ok_and(|reset| reset > now)
        })
    };
    let account_open = window_open(snapshot.resets_at.as_deref());
    let account_ratios = [
        (snapshot.primary_label.as_deref(), snapshot.five_hour_ratio),
        (
            snapshot.secondary_label.as_deref(),
            snapshot.seven_day_ratio,
        ),
    ]
    .map(|(label, ratio)| match provider {
        // Anthropic represents omitted account windows as zero in this cache.
        MultiAccountProviderKind::Anthropic => ratio.filter(|ratio| *ratio > 0.0),
        MultiAccountProviderKind::OpenAI => {
            ratio.filter(|_| label.is_some_and(is_codex_account_window))
        }
    });
    if account_open
        && snapshot.exhausted
        && (account_ratios.iter().any(Option::is_some)
            || (snapshot.five_hour_ratio.is_none() && snapshot.seven_day_ratio.is_none()))
    {
        return Some(1.0);
    }

    let model = jcode_provider_core::model_id::canonical(model);
    let model_ratios = snapshot.additional_windows.iter().filter_map(|window| {
        let label = window.label.to_ascii_lowercase();
        let matches_model = match provider {
            MultiAccountProviderKind::Anthropic => label.strip_suffix(" 7d").is_some_and(|scope| {
                matches!(scope, "fable" | "opus" | "sonnet" | "haiku")
                    && model.split('-').any(|segment| segment == scope)
            }),
            MultiAccountProviderKind::OpenAI => {
                (label == "codex spark" || label.starts_with("codex spark ("))
                    && model.split('-').any(|segment| segment == "spark")
            }
        };
        (matches_model && window_open(window.resets_at.as_deref())).then_some(window.usage_ratio)
    });
    account_ratios
        .into_iter()
        .flatten()
        .filter(|_| account_open)
        .chain(model_ratios)
        .filter(|ratio| (0.0..=1.0).contains(ratio))
        .max_by(f32::total_cmp)
}

fn is_codex_account_window(label: &str) -> bool {
    // The display cache can promote an additional quota to an empty primary slot.
    let label = label.to_ascii_lowercase();
    let label = label.strip_prefix("codex ").unwrap_or(&label);
    matches!(label, "5h" | "7d" | "1w" | "weekly" | "monthly")
        || ["-hour", "-day", "-second"].iter().any(|suffix| {
            label
                .strip_suffix(suffix)
                .is_some_and(|duration| duration.parse::<u64>().is_ok())
        })
}

fn contains_status_code(lower: &str, code: &str) -> bool {
    let bytes = lower.as_bytes();
    lower.match_indices(code).any(|(start, _)| {
        let before = start == 0 || !bytes[start - 1].is_ascii_digit();
        let end = start + code.len();
        let after = end == bytes.len() || !bytes[end].is_ascii_digit();
        before && after
    })
}

pub(super) fn parse_retry_after_secs(message: &str) -> Option<u64> {
    if let Some(secs) = jcode_provider_core::retry_after::retry_after_body_seconds(message) {
        return Some(secs.clamp(1, MAX_COOLDOWN_CAP_SECS));
    }
    for line in message.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(pos) = lower.find("retry_after_seconds") {
            let digits = lower[pos + "retry_after_seconds".len()..]
                .chars()
                .skip_while(|c| !c.is_ascii_digit())
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>();
            if let Ok(secs) = digits.parse::<u64>() && secs > 0 {
                return Some(secs.min(MAX_COOLDOWN_CAP_SECS));
            }
        }
    }
    let lower = message.to_ascii_lowercase();
    for marker in ["retry in ", "retry after ", "try again in ", "resets in "] {
        if let Some(idx) = lower.find(marker) {
            let tail = lower[idx + marker.len()..].trim_start();
            if let Some(secs) = parse_compact_duration_secs(tail) {
                return Some(secs.clamp(1, MAX_COOLDOWN_CAP_SECS));
            }
        }
    }
    None
}

fn parse_compact_duration_secs(text: &str) -> Option<u64> {
    let mut total: u64 = 0;
    let mut found = false;
    let mut rest = text;
    while !rest.is_empty() {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            break;
        }
        let num = digits.parse::<u64>().ok()?;
        rest = &rest[digits.len()..];
        let trimmed = rest.trim_start();
        if let Some(after) = trimmed.strip_prefix("hours").or_else(|| trimmed.strip_prefix("hour")).or_else(|| trimmed.strip_prefix('h')) {
            total = total.saturating_add(num.saturating_mul(3600));
            found = true;
            rest = after.trim_start();
        } else if let Some(after) = trimmed.strip_prefix("minutes").or_else(|| trimmed.strip_prefix("minute")).or_else(|| trimmed.strip_prefix("mins")).or_else(|| trimmed.strip_prefix("min")).or_else(|| trimmed.strip_prefix('m')) {
            total = total.saturating_add(num.saturating_mul(60));
            found = true;
            rest = after.trim_start();
        } else if let Some(after) = trimmed.strip_prefix("seconds").or_else(|| trimmed.strip_prefix("second")).or_else(|| trimmed.strip_prefix("secs")).or_else(|| trimmed.strip_prefix("sec")).or_else(|| trimmed.strip_prefix('s')) {
            total = total.saturating_add(num);
            found = true;
            rest = after.trim_start();
        } else {
            break;
        }
    }
    found.then_some(total)
}

pub(super) fn classify_error(message: &str) -> Option<LimitClassification> {
    let lower = message.to_ascii_lowercase();
    let retry_after_secs = parse_retry_after_secs(message);
    let summary: String = message.lines().next().unwrap_or(message).chars().take(180).collect();

    let context_hit = [
        "context length",
        "context_length",
        "context window",
        "maximum context",
        "prompt is too long",
        "input is too long",
        "too many tokens",
        "max tokens",
        "token limit",
        "token_limit",
        "413 payload too large",
        "413 request entity too large",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || contains_status_code(&lower, "413");
    if context_hit {
        return Some(LimitClassification {
            kind: LimitKind::ContextWindow,
            retry_after_secs: None,
            definitive_exhaustion: false,
            affects_shared_quota: false,
            recoverable_via_wait: false,
            summary,
        });
    }

    let auth_hit = [
        "authentication failed",
        "unauthorized",
        "forbidden",
        "access denied",
        "not accessible by integration",
        "credentials are not configured",
        "no credentials",
        "token exchange failed",
        "refresh token was previously rejected",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || contains_status_code(&lower, "401")
        || contains_status_code(&lower, "403");
    if auth_hit {
        return Some(LimitClassification {
            kind: LimitKind::AuthFailure,
            retry_after_secs: None,
            definitive_exhaustion: true,
            affects_shared_quota: true,
            recoverable_via_wait: false,
            summary,
        });
    }

    let credit_hit = [
        "credit balance",
        "credits have run out",
        "insufficient credit",
        "insufficient_quota",
        "payment required",
        "billing",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || contains_status_code(&lower, "402");
    if credit_hit {
        return Some(LimitClassification {
            kind: LimitKind::InsufficientCredits,
            retry_after_secs: None,
            definitive_exhaustion: true,
            affects_shared_quota: true,
            recoverable_via_wait: false,
            summary,
        });
    }

    let weekly_or_window = [
        "weekly limit",
        "weekly usage",
        "rolling window",
        "resets in ",
        "individual quota reached",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if weekly_or_window {
        return Some(LimitClassification {
            kind: LimitKind::WeeklyOrWindowLimit,
            retry_after_secs,
            definitive_exhaustion: true,
            affects_shared_quota: true,
            recoverable_via_wait: false,
            summary,
        });
    }

    let definitive = jcode_provider_core::is_definitive_usage_exhaustion(message)
        || lower.contains("exhausted its oauth usage");
    if definitive {
        return Some(LimitClassification {
            kind: LimitKind::SubscriptionQuota,
            retry_after_secs,
            definitive_exhaustion: true,
            affects_shared_quota: true,
            recoverable_via_wait: false,
            summary,
        });
    }

    let account_or_provider = [
        "usage_limit",
        "usage limit",
        "usage tier",
        "quota exceeded",
        "quota",
        "provider unavailable",
        "provider not available",
        "provider is unavailable",
        "provider currently unavailable",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || jcode_provider_core::parse_failover_prompt_message(message).is_some();
    if account_or_provider {
        let kind = if lower.contains("account") {
            LimitKind::AccountLimit
        } else if lower.contains("provider") {
            LimitKind::ProviderLimit
        } else {
            LimitKind::SubscriptionQuota
        };
        return Some(LimitClassification {
            kind,
            retry_after_secs,
            definitive_exhaustion: false,
            affects_shared_quota: true,
            recoverable_via_wait: retry_after_secs.is_some_and(|s| s <= SHORT_COOLDOWN_FALLBACK_SECS),
            summary,
        });
    }

    let rate_limit = [
        "rate limit",
        "rate_limit",
        "rate-limited",
        "too many requests",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || contains_status_code(&lower, "429");
    if rate_limit {
        return Some(LimitClassification {
            kind: LimitKind::RateLimit,
            retry_after_secs: retry_after_secs.or(Some(DEFAULT_RATE_LIMIT_COOLDOWN_SECS)),
            definitive_exhaustion: false,
            affects_shared_quota: false,
            recoverable_via_wait: retry_after_secs.is_some_and(|s| s <= SHORT_COOLDOWN_FALLBACK_SECS),
            summary,
        });
    }

    let transient = [
        "overloaded",
        "temporarily unavailable",
        "temporary failure",
        "service unavailable",
        "bad gateway",
        "gateway timeout",
        "worker timed out",
        "timed out",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || contains_status_code(&lower, "500")
        || contains_status_code(&lower, "502")
        || contains_status_code(&lower, "503")
        || contains_status_code(&lower, "504")
        || contains_status_code(&lower, "529");
    if transient {
        return Some(LimitClassification {
            kind: LimitKind::TransientProviderFailure,
            retry_after_secs: retry_after_secs.or(Some(DEFAULT_TRANSIENT_COOLDOWN_SECS)),
            definitive_exhaustion: false,
            affects_shared_quota: false,
            recoverable_via_wait: retry_after_secs.is_some_and(|s| s <= SHORT_COOLDOWN_FALLBACK_SECS),
            summary,
        });
    }

    if jcode_provider_core::classify_failover_error_message(message).should_failover() {
        return Some(LimitClassification {
            kind: LimitKind::ProviderLimit,
            retry_after_secs,
            definitive_exhaustion: false,
            affects_shared_quota: true,
            recoverable_via_wait: false,
            summary,
        });
    }

    None
}

pub(super) fn record_limit(state: &mut State, route: &ModelRoute, error: &str, now: u64) -> Option<LimitClassification> {
    let classification = classify_error(error)?;
    let selector = super::routing::selector(route);
    let group = shared_quota_group(route);
    let cooldown_until = if classification.definitive_exhaustion {
        classification.retry_after_secs.map(|s| now.saturating_add(s))
    } else {
        classification.retry_after_secs.map(|s| now.saturating_add(s))
    };

    state.limited_routes.insert(selector.clone(), classification.summary.clone());

    let health = state.model_health.entry(selector.clone()).or_insert_with(|| ModelHealth {
        route: selector.clone(),
        shared_group: group.clone(),
        available: true,
        quota_status: "unknown".into(),
        ..Default::default()
    });
    health.shared_group = group.clone();
    health.failure_count += 1;
    health.last_limit_kind = Some(classification.kind);
    health.last_error = Some(classification.summary.clone());
    if classification.kind != LimitKind::ContextWindow {
        health.available = false;
        health.cooldown_until_unix_secs = cooldown_until;
    }
    health.quota_status = if classification.definitive_exhaustion {
        format!("exhausted ({})", classification.kind.label())
    } else if let Some(until) = cooldown_until {
        format!("cooldown {}s ({})", until.saturating_sub(now), classification.kind.label())
    } else {
        classification.kind.label().to_string()
    };

    let shared_wide = classification.affects_shared_quota
        || (classification.kind == LimitKind::RateLimit && is_shared_subscription_group(route));
    if shared_wide {
        let shared = state.shared_quotas.entry(group.clone()).or_insert_with(|| SharedQuotaState {
            group: group.clone(),
            status: "healthy".into(),
            ..Default::default()
        });
        shared.last_limit_kind = Some(classification.kind);
        shared.reason = Some(classification.summary.clone());
        if classification.definitive_exhaustion || classification.kind.is_quota_or_account_wide() {
            shared.exhausted = true;
            shared.cooldown_until_unix_secs = cooldown_until;
            shared.status = format!("exhausted ({})", classification.kind.label());
        } else if let Some(until) = cooldown_until {
            shared.cooldown_until_unix_secs = Some(shared.cooldown_until_unix_secs.unwrap_or(0).max(until));
            shared.status = format!("cooldown {}s ({})", until.saturating_sub(now), classification.kind.label());
        }
    }
    Some(classification)
}

pub(super) fn record_success(
    state: &mut State,
    route: &ModelRoute,
    latency_ms: u64,
    context_window: usize,
    now: u64,
) {
    let selector = super::routing::selector(route);
    let group = shared_quota_group(route);
    state.limited_routes.remove(&selector);
    let health = state.model_health.entry(selector.clone()).or_insert_with(|| ModelHealth {
        route: selector,
        shared_group: group.clone(),
        available: true,
        quota_status: "healthy".into(),
        ..Default::default()
    });
    health.shared_group = group.clone();
    health.available = true;
    health.cooldown_until_unix_secs = None;
    health.success_count += 1;
    health.total_latency_ms = health.total_latency_ms.saturating_add(latency_ms);
    health.observed_context_window = Some(context_window);
    health.quota_status = "healthy".into();

    if let Some(shared) = state.shared_quotas.get_mut(&group)
        && !shared.exhausted
        && shared.cooldown_until_unix_secs.is_none_or(|until| until <= now)
    {
        shared.status = "healthy".into();
        shared.cooldown_until_unix_secs = None;
    }
}

fn is_shared_subscription_group(route: &ModelRoute) -> bool {
    matches!(
        RouteSelection::from_model_route(route).runtime_key,
        RuntimeKey::ClaudeOAuth
            | RuntimeKey::OpenAIOAuth
            | RuntimeKey::CodeAssistOAuth
            | RuntimeKey::Antigravity
            | RuntimeKey::JcodeSubscription
            | RuntimeKey::Copilot
            | RuntimeKey::Cursor
    )
}

/// Returns `Some(reason)` if `route` is currently blocked by an exhausted
/// quota, auth/credit failure, active cooldown, or an exhausted shared quota group.
pub(super) fn is_route_blocked(state: &State, route: &ModelRoute, now: u64) -> Option<String> {
    let selector = super::routing::selector(route);
    let group = shared_quota_group(route);

    if let Some(shared) = state.shared_quotas.get(&group) {
        if shared.exhausted {
            if let Some(until) = shared.cooldown_until_unix_secs
                && until <= now
                && !matches!(shared.last_limit_kind, Some(LimitKind::AuthFailure | LimitKind::InsufficientCredits))
            {
                // Cooldown elapsed
            } else {
                return Some(shared.reason.clone().unwrap_or_else(|| format!("Shared quota '{group}' exhausted")));
            }
        }
        if let Some(until) = shared.cooldown_until_unix_secs
            && until > now
        {
            return Some(format!("Shared quota '{group}' cooling down ({}s left)", until - now));
        }
    }

    if let Some(health) = state.model_health.get(&selector) {
        if !health.available {
            if let Some(until) = health.cooldown_until_unix_secs {
                if until > now {
                    return Some(format!("Model cooling down ({}s left)", until - now));
                }
            } else {
                return Some(health.last_error.clone().unwrap_or_else(|| "Model unavailable".into()));
            }
        }
    }

    if let Some(reason) = state.limited_routes.get(&selector) {
        // Legacy/explicit route limit without timed cooldown.
        if !state.model_health.contains_key(&selector) {
            return Some(reason.clone());
        }
    }

    None
}

pub(super) fn soonest_recoverable_cooldown_secs(
    state: &State,
    routes: &[ModelRoute],
    now: u64,
) -> Option<u64> {
    routes
        .iter()
        .filter_map(|route| {
            let selector = super::routing::selector(route);
            let group = shared_quota_group(route);
            if state.shared_quotas.get(&group).is_some_and(|shared| {
                shared.exhausted
                    && shared.cooldown_until_unix_secs.is_none_or(|until| until > now.saturating_add(SHORT_COOLDOWN_FALLBACK_SECS))
            }) {
                return None;
            }
            let health = state.model_health.get(&selector)?;
            if !matches!(health.last_limit_kind, Some(LimitKind::RateLimit | LimitKind::TransientProviderFailure)) {
                return None;
            }
            let until = health.cooldown_until_unix_secs?;
            let remaining = until.saturating_sub(now);
            (remaining > 0 && remaining <= SHORT_COOLDOWN_FALLBACK_SECS).then_some(remaining)
        })
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::MultiAccountProviderKind::{Anthropic, OpenAI};

    #[test]
    fn worker_quota_uses_only_current_windows_for_the_selected_model() {
        let mut snapshot = crate::usage::AccountUsageSnapshot {
            additional_windows: vec![
                crate::protocol::AccountUsageWindow {
                    label: "Fable 7d".into(),
                    usage_ratio: 0.94,
                    resets_at: None,
                },
                crate::protocol::AccountUsageWindow {
                    label: "Opus 7d".into(),
                    usage_ratio: 0.99,
                    resets_at: Some("2000-01-01T00:00:00Z".into()),
                },
            ],
            label: "work".into(),
            email: None,
            exhausted: false,
            primary_label: Some("5h".into()),
            five_hour_ratio: Some(0.73),
            secondary_label: Some("7d".into()),
            seven_day_ratio: Some(0.82),
            resets_at: None,
            error: None,
        };
        assert_eq!(
            snapshot_utilization(Anthropic, "claude-fable-5", &snapshot),
            Some(0.94)
        );
        assert_eq!(
            snapshot_utilization(Anthropic, "claude-opus-4-8", &snapshot),
            Some(0.82)
        );

        snapshot.primary_label = Some("Monthly".into());
        snapshot.secondary_label = Some("Code review (7d)".into());
        snapshot.additional_windows[0].label = "Codex Spark (5h)".into();
        assert_eq!(
            snapshot_utilization(OpenAI, "gpt-5.6", &snapshot),
            Some(0.73)
        );
        assert_eq!(
            snapshot_utilization(OpenAI, "gpt-5.3-codex-spark", &snapshot),
            Some(0.94)
        );
        snapshot.five_hour_ratio = Some(0.0);
        assert_eq!(
            snapshot_utilization(OpenAI, "gpt-5.6", &snapshot),
            Some(0.0)
        );

        snapshot.exhausted = true;
        assert_eq!(
            snapshot_utilization(OpenAI, "gpt-5.6", &snapshot),
            Some(1.0)
        );
        snapshot.resets_at = Some("2000-01-01T00:00:00Z".into());
        assert_eq!(snapshot_utilization(OpenAI, "gpt-5.6", &snapshot), None);
    }
}
