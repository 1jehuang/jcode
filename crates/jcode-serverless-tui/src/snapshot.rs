//! One immutable generation of telemetry and its display indexes. Build it on
//! the poller, not under the publication lock or on every cursor movement.
use super::*;
use jcode_serverless::gateway::{TenantEntitlementSnapshot, TenantOnboardingSnapshot};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
struct Tenant {
    vault: Option<usize>,
    entitlement: Option<usize>,
    onboarding: Option<usize>,
    background: HashSet<String>,
}

pub(crate) struct Snapshot {
    raw: GatewayStatusSnapshot,
    tenants: HashMap<String, Tenant>,
    pub rows: Vec<session_columns::order::Row>,
    pub errors: Vec<usize>,
    pub live_count: usize,
    pub baseline: Option<String>,
    pub oldest_turn: Option<u64>,
    pub provider_count: usize,
    pub people: [Vec<usize>; 4],
    pub stuck: usize,
    pub not_started: usize,
    pub completed: usize,
}

impl std::ops::Deref for Snapshot {
    type Target = GatewayStatusSnapshot;

    fn deref(&self) -> &Self::Target {
        &self.raw
    }
}

impl Snapshot {
    pub fn prepare(raw: GatewayStatusSnapshot) -> Arc<Self> {
        let mut tenants = HashMap::<String, Tenant>::new();
        let mut provider_count = 0;
        for (i, v) in raw.vault.iter().enumerate() {
            tenants
                .entry(v.tenant_id.clone())
                .or_default()
                .vault
                .get_or_insert(i);
            provider_count += v.providers.len();
        }
        for (i, e) in raw.tenant_entitlements.iter().enumerate() {
            tenants
                .entry(e.tenant_id.clone())
                .or_default()
                .entitlement
                .get_or_insert(i);
        }
        let mut people: [Vec<usize>; 4] = Default::default();
        let (mut stuck, mut not_started, mut completed) = (0, 0, 0);
        for (i, o) in raw.onboarding.iter().enumerate() {
            tenants
                .entry(o.tenant_id.clone())
                .or_default()
                .onboarding
                .get_or_insert(i);
            match o.state.as_str() {
                "stuck" => stuck += 1,
                "not_started" => not_started += 1,
                "completed" => completed += 1,
                _ => {}
            }
            if o.state != "completed" || !o.events.is_empty() {
                people[0].push(i);
            }
        }
        // Compute last activity once per person rather than per sort comparison.
        people[0].sort_by_cached_key(|&i| {
            let o = &raw.onboarding[i];
            (
                onboarding_dash::state_rank(o),
                std::cmp::Reverse(onboarding_dash::last_activity(o)),
            )
        });
        let [all, pending, new, done] = &mut people;
        for &i in all.iter() {
            match raw.onboarding[i].state.as_str() {
                "stuck" => pending.push(i),
                "not_started" => new.push(i),
                "completed" => done.push(i),
                _ => {}
            }
        }
        let background = transcript::background_sessions(&raw);
        let rows = session_columns::order::rows(&raw, &background);
        for (tenant, id) in background {
            tenants
                .entry(tenant.to_owned())
                .or_default()
                .background
                .insert(id.to_owned());
        }
        Arc::new(Self {
            live_count: rows.iter().filter(|r| r.live()).count(),
            baseline: session_columns::newest_baseline(&raw).map(str::to_owned),
            oldest_turn: raw.recent_turns.iter().map(|t| t.at_unix_s).min(),
            errors: errors::newest(&raw),
            raw,
            tenants,
            rows,
            provider_count,
            people,
            stuck,
            not_started,
            completed,
        })
    }

    pub fn entitlement(&self, tenant: &str) -> Option<&TenantEntitlementSnapshot> {
        Some(&self.tenant_entitlements[self.tenants.get(tenant)?.entitlement?])
    }

    pub fn person(&self, tenant: &str) -> Option<&TenantOnboardingSnapshot> {
        Some(&self.onboarding[self.tenants.get(tenant)?.onboarding?])
    }

    pub fn is_background(&self, tenant: &str, session: &str) -> bool {
        self.tenants
            .get(tenant)
            .is_some_and(|t| t.background.contains(session))
    }

    pub fn email(&self, tenant: &str) -> &str {
        self.tenants
            .get(tenant)
            .and_then(|t| t.vault)
            .and_then(|i| self.vault[i].email.as_deref())
            .map(str::trim)
            .filter(|email| !email.is_empty())
            // Tenants without vault credentials can have a login email on disk.
            .or_else(|| {
                self.entitlement(tenant)?
                    .email
                    .as_deref()
                    .map(str::trim)
                    .filter(|email| !email.is_empty())
            })
            .unwrap_or("Email unavailable")
    }
}
