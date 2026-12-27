//! Legacy replay fallback. Only the selected session can attest to a served
//! account. The tenant's current vault is an anonymous inventory, not history.
use super::*;
use crate::session_columns::semver_label;
use jcode_serverless::gateway::{account_oauth_mode, valid_served_model};
use std::collections::HashSet;

#[cfg(test)]
mod tests;

const MAX_ACCOUNTS: usize = 16;

/// Accept the dashboard's HTTP(S) endpoint or bare socket address. Never pass
/// userinfo, a proxy path, a query or arbitrary operator text to the viewer.
pub(super) fn gateway_host(endpoint: &str) -> Option<&str> {
    let addr = endpoint
        .strip_prefix("https://")
        .or_else(|| endpoint.strip_prefix("http://"))
        .unwrap_or(endpoint)
        .split(['/', '?', '#'])
        .next()?;
    let host = match addr.rsplit_once(':') {
        Some((host, port)) if !addr.ends_with(']') => {
            if !port.bytes().all(|c| c.is_ascii_digit()) || !matches!(port.parse::<u16>(), Ok(1..))
            {
                return None;
            }
            host
        }
        _ => addr,
    };
    if let Some(ip) = host.strip_prefix('[') {
        if ip.strip_suffix(']')?.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
    } else if host.len() > 253
        || !host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
    {
        return None;
    }
    Some(addr)
}

#[derive(Default)]
pub(super) struct TenantFacts {
    monthly_used_pct: Option<u8>,
    slots: Vec<&'static str>,
}

// Only these providers have BYOK upload slots. A suffix is a slot number,
// never an account label or evidence of an authentication method.
const PROVIDERS: [&str; 4] = ["openai", "anthropic", "gemini", "openrouter"];

fn slot_provider(slot: &str) -> Option<&'static str> {
    let provider = match slot.split_once('#') {
        Some((provider, n))
            if n.bytes().all(|c| c.is_ascii_digit()) && matches!(n.parse::<u16>(), Ok(2..)) =>
        {
            provider
        }
        Some(_) => return None,
        None => slot,
    };
    PROVIDERS.into_iter().find(|&p| p == provider)
}

impl TenantFacts {
    pub(super) fn new(snap: &GatewayStatusSnapshot, tenant: &str) -> Self {
        let monthly_used_pct = snap
            .tenant_entitlements
            .iter()
            .find(|e| e.tenant_id == tenant)
            .and_then(|e| {
                let limit = e.limit_seconds.filter(|&n| n > 0)?;
                let used = limit.saturating_sub(e.remaining_seconds?);
                Some((100.0 * used as f64 / limit as f64).round() as u8)
            });
        let mut seen = HashSet::new();
        let slots = snap
            .vault
            .iter()
            .find(|v| v.tenant_id == tenant)
            .into_iter()
            .flat_map(|v| &v.providers)
            .filter(|s| seen.insert(*s))
            .filter_map(|s| slot_provider(s))
            .take(MAX_ACCOUNTS)
            .collect();
        Self {
            monthly_used_pct,
            slots,
        }
    }
}

fn served(key: &str) -> Option<(&'static str, Option<&'static str>)> {
    // These two use the same pool key as their provider. Gemini can be either
    // OAuth or an API key, so its method is unknown even with a receipt.
    match key {
        "gemini" => return Some(("gemini", None)),
        "openrouter" => return Some(("openrouter", Some("api_key"))),
        _ => {}
    }
    if key
        .split_once(':')
        .is_some_and(|(_, label)| label.trim().is_empty() || label.chars().any(char::is_control))
    {
        return None;
    }
    let provider = match key.split(':').next()? {
        "claude" | "anthropic-api" => "anthropic",
        "openai" | "openai-api" => "openai",
        _ => return None,
    };
    let Ok(oauth) = account_oauth_mode(provider, key) else {
        // An unrecognized credential cannot establish a replay login method.
        return None;
    };
    Some((provider, Some(if oauth { "oauth" } else { "api_key" })))
}

fn version(raw: Option<&str>) -> Option<String> {
    raw.and_then(semver_label).map(|v| format!("v{v}"))
}

impl ReplaySource {
    pub(super) fn apply_startup(&self, file: &mut Value, saved: &Value, info: &SessionInfo) {
        let completed = self.turns.iter().rev().filter(|t| attempts::success(t));
        let latest = completed.clone().next();
        let receipt = saved["last_served_account"].as_str();
        // Inspect the last successful turn BEFORE skipping unknown accounts.
        // An older login may be shown but must not be marked active by default.
        let active = receipt.or_else(|| latest?.served_account.as_deref());
        let mut seen = HashSet::new();
        let mut accounts: Vec<_> = receipt
            .into_iter()
            .chain(completed.filter_map(|t| t.served_account.as_deref()))
            .filter_map(|key| {
                let (provider, method) = served(key)?;
                seen.insert(key).then(
                    || json!({"provider":provider, "method":method, "active":Some(key) == active}),
                )
            })
            .take(MAX_ACCOUNTS)
            .collect();
        let source = if !accounts.is_empty() {
            "served"
        } else if !info.tenant.slots.is_empty() {
            accounts.extend(
                info.tenant
                    .slots
                    .iter()
                    .map(|p| json!({"provider":p, "method":null, "active":false})),
            );
            "vault"
        } else {
            "unknown"
        };
        let usage = info.usage.as_ref();
        let mut startup = json!({
            "runtime_version":version(usage.and_then(|u| u.runtime_version.as_deref())),
            "client_version":version(usage.and_then(|u| u.client_version.as_deref())
                .or_else(|| self.turns.last()?.client_version.as_deref())),
            "monthly_used_pct":info.tenant.monthly_used_pct,
            "source":source, "accounts":accounts,
        });
        if let Some(host) = &self.host {
            startup["host"] = json!(host);
        }
        file["replay_facts"]["startup"] = startup;
        if let Some(live) = file["replay_facts"]["live_progress"].as_object_mut() {
            live.remove("served_account");
        }
        if file["model"].is_null()
            && let Some(model) = saved["last_served_model"]
                .as_str()
                .filter(|m| valid_served_model(m))
                .or_else(|| {
                    latest?
                        .served_model
                        .as_deref()
                        .filter(|m| valid_served_model(m))
                })
        {
            file["model"] = json!(model);
        }
        if file["provider_key"].is_null()
            && let Some(provider) = receipt.and_then(served).map(|(p, _)| p).or_else(|| {
                Some(latest?.provider.as_str()).filter(|p| PROVIDERS.contains(p) || *p == "worker")
            })
        {
            file["provider_key"] = json!(provider);
        }
    }
}
