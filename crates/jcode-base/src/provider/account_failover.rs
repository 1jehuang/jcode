use super::ActiveProvider;

impl super::MultiProvider {
    /// A stored OAuth login does not imply this request uses it. Explicit API
    /// routes, and Auto requests that resolved to an API key, must never rotate
    /// OAuth accounts or poison their cooldowns.
    pub(super) fn provider_uses_oauth_accounts(&self, provider: ActiveProvider) -> bool {
        let runtime = match provider {
            ActiveProvider::Claude => self.anthropic_provider(),
            ActiveProvider::OpenAI => self.openai_provider(),
            _ => None,
        };
        let Some(runtime) = runtime else {
            return false;
        };
        if let Some(credential) = runtime.active_resolved_credential() {
            return credential.is_subscription();
        }
        match runtime.credential_mode() {
            super::CredentialMode::OAuth => true,
            super::CredentialMode::ApiKey => false,
            super::CredentialMode::Auto => match (provider, runtime.oauth_account_scope()) {
                (ActiveProvider::Claude, jcode_provider_core::AccountScope::Default) => {
                    crate::auth::claude::load_default_credentials().is_ok()
                }
                (ActiveProvider::OpenAI, jcode_provider_core::AccountScope::Default) => {
                    crate::auth::codex::load_default_oauth_credentials().is_ok()
                }
                (ActiveProvider::Claude, _) => crate::auth::claude::load_credentials().is_ok(),
                (ActiveProvider::OpenAI, _) => crate::auth::codex::load_oauth_credentials().is_ok(),
                _ => false,
            },
        }
    }

    pub(super) fn provider_runtime_cooldown_key(&self, provider: ActiveProvider) -> &'static str {
        match provider {
            ActiveProvider::OpenAI if !self.provider_uses_oauth_accounts(provider) => "openai-api",
            ActiveProvider::Claude if !self.provider_uses_oauth_accounts(provider) => {
                "anthropic-api"
            }
            _ => Self::provider_key(provider),
        }
    }
}

pub(super) fn multi_account_provider_kind(
    provider: ActiveProvider,
) -> Option<crate::usage::MultiAccountProviderKind> {
    match provider {
        ActiveProvider::Claude => Some(crate::usage::MultiAccountProviderKind::Anthropic),
        ActiveProvider::OpenAI => Some(crate::usage::MultiAccountProviderKind::OpenAI),
        _ => None,
    }
}

pub(super) fn account_usage_probe(
    provider: ActiveProvider,
) -> Option<crate::usage::AccountUsageProbe> {
    let kind = multi_account_provider_kind(provider)?;
    crate::usage::account_usage_probe_sync(kind)
}

pub(super) fn same_provider_account_failover_enabled() -> bool {
    crate::config::Config::load()
        .provider
        .same_provider_account_failover
}

pub(super) fn active_account_label_for_provider(provider: ActiveProvider) -> Option<String> {
    match provider {
        ActiveProvider::Claude => crate::auth::claude::active_account_label(),
        ActiveProvider::OpenAI => crate::auth::codex::active_account_label(),
        _ => None,
    }
}

fn same_provider_account_rotation(provider: ActiveProvider) -> Vec<String> {
    let current = active_account_label_for_provider(provider);
    same_provider_account_rotation_from(provider, current.as_deref())
}

fn same_provider_account_rotation_from(
    provider: ActiveProvider,
    current_label: Option<&str>,
) -> Vec<String> {
    let prefix = match provider {
        ActiveProvider::Claude => "claude",
        ActiveProvider::OpenAI => "openai",
        _ => return Vec::new(),
    };
    // Routing must not synchronously query every login's usage endpoint. The
    // live request is the authoritative probe and failures establish a scoped
    // cooldown, which we can inspect without network IO or switching accounts.
    let labels: Vec<String> = match provider {
        ActiveProvider::Claude => crate::auth::claude::list_accounts()
            .unwrap_or_default()
            .into_iter()
            .map(|account| account.label)
            .collect(),
        ActiveProvider::OpenAI => crate::auth::codex::list_accounts()
            .unwrap_or_default()
            .into_iter()
            .map(|account| account.label)
            .collect(),
        _ => Vec::new(),
    };
    // Only auto-switch pool members rotate, cycling in the user's order from
    // the account after the current one.
    crate::auth::account_pool::AccountPool::load().rotation(prefix, current_label, &labels)
}

pub(super) fn same_provider_account_candidates(provider: ActiveProvider) -> Vec<String> {
    let current = active_account_label_for_provider(provider);
    same_provider_account_candidates_from(provider, current.as_deref())
}

pub(super) fn same_provider_account_candidates_from(
    provider: ActiveProvider,
    current: Option<&str>,
) -> Vec<String> {
    // Never clear a known cooldown just to try the same spent login again.
    same_provider_account_rotation_from(provider, current)
        .into_iter()
        .filter(|label| {
            super::models::provider_unavailability_detail_for_account_label(
                super::MultiProvider::provider_key(provider),
                Some(label),
            )
            .is_none()
                && multi_account_provider_kind(provider)
                    .is_none_or(|kind| !crate::usage::account_known_exhausted(kind, label))
        })
        .collect()
}

/// Whether another pool login is ready, based on local account cooldowns only.
pub fn has_eligible_alternate_account(provider: &str) -> bool {
    let provider = match provider {
        "claude" | "anthropic" => ActiveProvider::Claude,
        "openai" => ActiveProvider::OpenAI,
        _ => return false,
    };
    same_provider_account_failover_enabled()
        && active_account_label_for_provider(provider).is_some()
        && !same_provider_account_candidates(provider).is_empty()
}

/// Whether the multi-account router owns an OAuth account failure. Includes
/// cooling-down pool members so the final login in a rotation also returns its
/// failure immediately rather than sleeping before reporting pool exhaustion.
pub fn has_alternate_account_in_pool(provider: &str) -> bool {
    let provider = match provider {
        "claude" | "anthropic" => ActiveProvider::Claude,
        "openai" => ActiveProvider::OpenAI,
        _ => return false,
    };
    same_provider_account_failover_enabled()
        && active_account_label_for_provider(provider).is_some()
        && !same_provider_account_rotation(provider).is_empty()
}

pub(super) fn account_switch_guidance(provider: ActiveProvider) -> Option<String> {
    let kind = multi_account_provider_kind(provider)?;
    active_account_label_for_provider(provider)?;
    let alternatives = same_provider_account_candidates(provider);
    Some(if alternatives.is_empty() {
        format!(
            "No alternate {} accounts are ready in the auto-switch pool. Use `/usage` to inspect limits and reset times.",
            kind.display_name()
        )
    } else {
        format!(
            "Alternate {} accounts in the auto-switch pool: {}. Use `/usage` to inspect limits.",
            kind.display_name(),
            alternatives.join(", ")
        )
    })
}

fn error_looks_like_usage_limit(summary: &str) -> bool {
    let lower = summary.to_ascii_lowercase();
    [
        "quota",
        "insufficient_quota",
        "rate limit",
        "rate_limit",
        "rate_limit_exceeded",
        "too many requests",
        "billing",
        "credit",
        "payment required",
        "usage exhausted",
        "limit reached",
        "429",
        "402",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub(super) fn maybe_annotate_limit_summary(provider: ActiveProvider, summary: String) -> String {
    if !error_looks_like_usage_limit(&summary) {
        return summary;
    }
    let Some(guidance) = account_switch_guidance(provider) else {
        return summary;
    };
    if summary.contains(&guidance) {
        return summary;
    }
    format!("{}. {}", summary, guidance)
}
