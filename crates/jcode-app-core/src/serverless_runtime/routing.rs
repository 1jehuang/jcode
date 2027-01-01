//! Account-identity state shared by this tenant's provider instances. Vault slot
//! positions may change on every sync and are never persisted as identities.
use jcode_provider_core::{
    AccountAdmission, AccountBlock, AccountEvent, AccountHealth, QuotaObservation,
    VAULT_ROUTING_MANIFEST_VERSION, VaultAccountRoute, VaultRoutingManifest,
    rotate_account_candidates,
};
use jcode_serverless::TenantStore;
use jcode_serverless::gateway::MobileAccountPreview;
use std::collections::BTreeMap;

/// A snapshot is useful only until the next admission or outcome. Never
/// replace the tenant's file with state cached by a different session.
pub(super) enum Health {
    Shared(TenantStore),
    #[cfg(test)]
    Memory(std::sync::Mutex<RoutingState>),
}

impl Health {
    #[cfg(test)]
    fn lock_memory(
        state: &std::sync::Mutex<RoutingState>,
    ) -> anyhow::Result<std::sync::MutexGuard<'_, RoutingState>> {
        state
            .lock()
            .map_err(|_| anyhow::anyhow!("in-memory routing health lock poisoned"))
    }

    pub(super) async fn read(&self) -> anyhow::Result<RoutingState> {
        match self {
            Self::Shared(store) => {
                store
                    .with_account_health(false, || RoutingState::load(store))
                    .await
            }
            #[cfg(test)]
            Self::Memory(state) => Ok(Self::lock_memory(state)?.clone()),
        }
    }

    /// The common case stays read-only. If recovery matters, repeat the
    /// comparison against the latest disk state under the tenant write lock.
    pub(super) async fn reconcile(
        &self,
        manifest: Option<&VaultRoutingManifest>,
        provider: &str,
    ) -> anyhow::Result<RoutingState> {
        let mut snapshot = self.read().await?;
        let Some(manifest) = manifest else {
            return Ok(snapshot);
        };
        if !snapshot.recover(manifest, provider, now_unix_ms()) {
            return Ok(snapshot);
        }
        self.update(|current| {
            current.recover(manifest, provider, now_unix_ms());
        })
        .await
    }

    pub(super) async fn update(
        &self,
        apply: impl FnOnce(&mut RoutingState),
    ) -> anyhow::Result<RoutingState> {
        match self {
            Self::Shared(store) => {
                store
                    .with_account_health(true, || {
                        // Apply just this outcome under the lock. A union of snapshots
                        // could resurrect a cooldown cleared by a newer request.
                        let mut current = RoutingState::load(store)?;
                        apply(&mut current);
                        current.save(store)?;
                        Ok(current)
                    })
                    .await
            }
            #[cfg(test)]
            Self::Memory(state) => {
                let mut current = Self::lock_memory(state)?;
                apply(&mut current);
                Ok(current.clone())
            }
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct RoutingState {
    accounts: BTreeMap<(String, String), AccountHealth<u64>>,
    // A watermark is not positive quota. It only prevents replay of an older
    // dated denial by another turn, an old vault revision or a late writer.
    recovered: BTreeMap<String, u64>,
    sticky: BTreeMap<String, String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HealthSnapshot {
    version: u32,
    unavailable: Vec<(String, String, u64, u64)>,
    /// Older generations still enforce the full deadline in `unavailable`.
    /// Older reason-less rows are decoded by the bounded v1 migration below.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    quota_resets: Vec<(String, String, u64)>,
    /// Lossless evidence for new writers. A draining v1 writer may drop
    /// this field, so always preserve and cross-check the v1 projection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    blockers: Vec<(String, String, AccountHealth<u64>)>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    recovered: BTreeMap<String, u64>,
    sticky: BTreeMap<String, String>,
}

const HEALTH_PATH: &str = "routing/account-health-v1.json";

/// Pre-reason v1 writers used at most five minutes for an account cooldown
/// (including capped Retry-After). Only an ordinary, structured plan denial
/// could write a longer deadline for a named OpenAI subscription. Preserve the
/// entire possible cooldown even when v1 combined both failures in one tuple.
/// Other untyped records, including implausible deadlines, stay cooldowns.
fn legacy_health(
    account: &(String, String),
    until: u64,
    observed: u64,
    reset: Option<u64>,
) -> AccountHealth<u64> {
    const MAX_V1_COOLDOWN_MS: u64 = 300_000;
    let aggregate = AccountBlock { observed, until };
    let possible_cooldown = observed.saturating_add(MAX_V1_COOLDOWN_MS);
    let plan_only_deadline = account.0 == "openai"
        && account
            .1
            .strip_prefix("openai:")
            .is_some_and(|label| !label.is_empty() && label != "default")
        && until > possible_cooldown
        && until - observed <= QuotaObservation::MAX_RESET_MS;
    let reset = reset.or_else(|| plan_only_deadline.then_some(until));
    let quota = reset.map(|until| AccountBlock { observed, until });
    // Even a reason-tagged v1 tuple can hide a shorter independent
    // cooldown. Without separate evidence retain its full possible range.
    let cooldown = Some(if plan_only_deadline && reset == Some(until) {
        AccountBlock {
            observed,
            until: possible_cooldown,
        }
    } else {
        aggregate
    });
    AccountHealth { quota, cooldown }
}

fn identity(route: &VaultAccountRoute) -> (String, String) {
    (route.provider.clone(), route.account_key.clone())
}

/// Mobile can select a provider and a model, not an account. Preview the
/// same first attempt as complete_on_snapshot, including tenant cooldowns
/// and sticky ties. This is not a reservation or a serving receipt.
pub(super) fn mobile_oauth(
    store: &TenantStore,
    manifest: &VaultRoutingManifest,
    provider: &str,
) -> anyhow::Result<Option<MobileAccountPreview>> {
    let mut health = RoutingState::load(store)?;
    let now = now_unix_ms();
    health.recover(manifest, provider, now);
    let selected = match health.candidates(manifest, provider, now) {
        Some(pool) => pool.into_iter().next(),
        None => manifest
            .routes
            .iter()
            .find(|r| r.provider == provider && r.slot == provider),
    };
    selected
        .map(|route| MobileAccountPreview::for_route(route, manifest))
        .transpose()
}

impl RoutingState {
    fn load(store: &TenantStore) -> anyhow::Result<Self> {
        let mut state = Self::default();
        match store.read_scoped(HEALTH_PATH) {
            Ok(bytes) => {
                let snapshot: HealthSnapshot = serde_json::from_slice(&bytes)?;
                anyhow::ensure!(
                    snapshot.version == 1,
                    "unsupported tenant routing health version"
                );
                anyhow::ensure!(
                    snapshot.unavailable.len() <= 4096
                        && snapshot.quota_resets.len() <= snapshot.unavailable.len()
                        && snapshot.blockers.len() <= snapshot.unavailable.len()
                        && snapshot.recovered.len() <= 4096
                        && snapshot.sticky.len() <= 64,
                    "tenant routing health snapshot too large"
                );
                let now = now_unix_ms();
                state.recovered = snapshot.recovered;
                state.recovered.retain(|_, at| {
                    (1..=now).contains(at) && now - *at < QuotaObservation::MAX_RESET_MS
                });
                let mut resets: BTreeMap<_, _> = snapshot
                    .quota_resets
                    .into_iter()
                    .map(|(p, k, v)| ((p, k), v))
                    .collect();
                let mut blockers: BTreeMap<_, _> = snapshot
                    .blockers
                    .into_iter()
                    .map(|(p, k, v)| ((p, k), v))
                    .collect();
                for (provider, key, until, observed) in snapshot.unavailable {
                    if until <= now {
                        continue;
                    }
                    let account = (provider, key);
                    let reset = resets.remove(&account).filter(|reset| *reset <= until);
                    let mut health = blockers
                        .remove(&account)
                        .filter(|health| {
                            health.until() == Some(until)
                                && health.latest_failure() == Some(observed)
                                && health.quota.map(|b| b.until) == reset
                                && [health.cooldown, health.quota]
                                    .into_iter()
                                    .flatten()
                                    .all(|b| b.observed < b.until)
                        })
                        .unwrap_or_else(|| legacy_health(&account, until, observed, reset));
                    health.transition(AccountEvent::Expire { now });
                    anyhow::ensure!(
                        state.accounts.insert(account, health).is_none(),
                        "duplicate tenant health identity"
                    );
                }
                state.sticky = snapshot.sticky;
            }
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {}
            Err(error) => return Err(error),
        }
        Ok(state)
    }

    fn save(&self, store: &TenantStore) -> anyhow::Result<()> {
        let now = now_unix_ms();
        let mut snapshot = HealthSnapshot {
            version: 1,
            unavailable: Vec::new(),
            quota_resets: Vec::new(),
            blockers: Vec::new(),
            recovered: self.recovered.clone(),
            sticky: self.sticky.clone(),
        };
        for ((provider, key), &state) in &self.accounts {
            let mut state = state;
            state.transition(AccountEvent::Expire { now });
            if let (Some(until), Some(observed)) = (state.until(), state.latest_failure()) {
                snapshot
                    .unavailable
                    .push((provider.clone(), key.clone(), until, observed));
                if let Some(quota) = state.quota {
                    snapshot
                        .quota_resets
                        .push((provider.clone(), key.clone(), quota.until));
                }
                snapshot
                    .blockers
                    .push((provider.clone(), key.clone(), state));
            }
        }
        anyhow::ensure!(
            snapshot.unavailable.len() <= 4096
                && snapshot.quota_resets.len() <= snapshot.unavailable.len()
                && snapshot.recovered.len() <= 4096
                && snapshot.sticky.len() <= 64,
            "tenant routing health snapshot too large"
        );
        let bytes = serde_json::to_vec(&snapshot)?;
        store.replace_scoped(HEALTH_PATH, &bytes)
    }

    fn recover(&mut self, manifest: &VaultRoutingManifest, provider: &str, now: u64) -> bool {
        if provider != "openai" || manifest.version != VAULT_ROUTING_MANIFEST_VERSION {
            return false;
        }
        let mut changed = false;
        for route in &manifest.routes {
            let Some(probe_started) = route.recovery_at(now) else {
                continue;
            };
            if manifest
                .routes
                .iter()
                .filter(|other| {
                    other.provider == provider && other.account_key == route.account_key
                })
                .count()
                != 1
            {
                continue;
            }
            let barrier = self.recovered.entry(route.account_key.clone()).or_default();
            if *barrier < probe_started {
                *barrier = probe_started;
                changed = true;
            }
            let key = identity(route);
            if let Some(state) = self.accounts.get_mut(&key)
                && state.transition(AccountEvent::QuotaRecovered { probe_started })
            {
                changed = true;
                if state.until().is_none() {
                    self.accounts.remove(&key);
                }
            }
        }
        changed
    }

    pub fn mark_unavailable(&mut self, route: &VaultAccountRoute, until: u64, observed: u64) {
        self.accounts
            .entry(identity(route))
            .or_default()
            .transition(AccountEvent::Cooldown(AccountBlock { observed, until }));
    }

    pub fn mark_exhausted(&mut self, route: &VaultAccountRoute, until: u64, observed: u64) {
        if route.openai_login()
            && self
                .recovered
                .get(&route.account_key)
                .is_some_and(|at| observed < *at)
        {
            return;
        }
        self.accounts
            .entry(identity(route))
            .or_default()
            .transition(AccountEvent::QuotaDenied(AccountBlock { observed, until }));
    }

    fn admission(&self, route: &VaultAccountRoute, now: u64) -> AccountAdmission {
        let recovered = self.recovered.get(&route.account_key).copied();
        self.accounts
            .get(&identity(route))
            .copied()
            .unwrap_or_else(AccountHealth::default)
            .admission(
                route.quota_after_recovery(now, recovered),
                route.unavailable_until_unix_ms,
                now,
            )
    }

    pub fn require_healthy(&self, route: &VaultAccountRoute, now: u64) -> anyhow::Result<()> {
        use jcode_serverless::gateway::VaultRouteError;
        match self.admission(route, now) {
            AccountAdmission::Exhausted => Err(VaultRouteError::Exhausted.into()),
            AccountAdmission::CoolingDown => Err(VaultRouteError::CoolingDown.into()),
            AccountAdmission::Ready => Ok(()),
        }
    }

    #[cfg(test)]
    pub fn quota_exhausted(&self, route: &VaultAccountRoute, now: u64) -> bool {
        self.admission(route, now) == AccountAdmission::Exhausted
    }

    pub fn mark_success(&mut self, route: &VaultAccountRoute, request_started: u64) {
        let key = identity(route);
        if let Some(state) = self.accounts.get_mut(&key)
            && !state.transition(AccountEvent::Accepted { request_started })
        {
            return;
        }
        self.sticky
            .insert(route.provider.clone(), route.account_key.clone());
        self.accounts.remove(&key);
    }

    pub fn ready(&self, route: &VaultAccountRoute, now: u64) -> bool {
        route.auto_switch && self.healthy(route, now)
    }

    pub fn healthy(&self, route: &VaultAccountRoute, now: u64) -> bool {
        self.admission(route, now) == AccountAdmission::Ready
    }

    /// None means no consent to route, so callers use the primary slot only.
    /// Some(empty) means an enrolled pool has no ready credentials. Do not
    /// silently fall back to its known-exhausted primary in that case.
    pub fn candidates<'a>(
        &self,
        manifest: &'a VaultRoutingManifest,
        provider: &str,
        now: u64,
    ) -> Option<Vec<&'a VaultAccountRoute>> {
        let source = manifest
            .routes
            .iter()
            .find(|route| route.slot == provider)?;
        self.candidates_for_source(manifest, provider, &source.account_key, now)
    }

    pub fn candidates_for_source<'a>(
        &self,
        manifest: &'a VaultRoutingManifest,
        provider: &str,
        source_account_key: &str,
        now: u64,
    ) -> Option<Vec<&'a VaultAccountRoute>> {
        if manifest.version != VAULT_ROUTING_MANIFEST_VERSION || !manifest.failover_enabled {
            return None;
        }
        let source = manifest
            .routes
            .iter()
            .find(|route| route.provider == provider && route.account_key == source_account_key)?;
        if !source.auto_switch || source.provider != provider {
            return None;
        }
        // Ambiguous identities or duplicate slots cannot safely bind metadata
        // to the secret returned by the proxy. Refuse this snapshot entirely.
        let mut slots = std::collections::BTreeSet::new();
        let mut identities = std::collections::BTreeSet::new();
        if manifest.routes.iter().any(|route| {
            route.slot.is_empty()
                || !slots.insert(&route.slot)
                || (route.provider == provider
                    && (route.account_key.is_empty() || !identities.insert(&route.account_key)))
        }) {
            return None;
        }
        let mut routes: Vec<_> = manifest
            .routes
            .iter()
            .filter(|route| route.provider == provider && self.ready(route, now))
            .collect();
        let rank = |route: &&VaultAccountRoute| route.rank_at(now);
        jcode_provider_core::order_account_candidates(&mut routes, rank);
        // A healthy sticky identity stays first only within its rank. User
        // priority and fresh known health still outrank session affinity.
        if let Some(position) = self
            .sticky
            .get(provider)
            .and_then(|key| routes.iter().position(|route| &route.account_key == key))
        {
            let current = routes.remove(position);
            routes.insert(0, current);
            jcode_provider_core::order_account_candidates(&mut routes, rank);
        }
        Some(routes)
    }

    pub fn rotate_after(&self, routes: &mut Vec<&VaultAccountRoute>, current: &str) {
        let now = now_unix_ms();
        jcode_provider_core::order_account_candidates(routes, |route| route.rank_at(now));
        let position = routes.iter().position(|route| route.account_key == current);
        rotate_account_candidates(routes, position, |route| route.rank_at(now));
    }
}

pub(super) fn now_unix_ms() -> u64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_millis().min(u128::from(u64::MAX)) as u64,
        Err(_) => {
            crate::logging::warn("Routing clock is before the Unix epoch");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn personal_manifest(now: u64) -> VaultRoutingManifest {
        let mut m = manifest();
        for (i, route) in m.routes.iter_mut().enumerate() {
            route.provider = "openai".into();
            route.slot = ["openai#2", "openai#3", "openai"][i].into();
            route.account_key = ["openai:personal", "openai:work", "openai-api"][i].into();
            route.priority = if i == 2 { 2 } else { 1 };
        }
        m.routes[0].set_quota_observation(QuotaObservation::Headroom {
            observed_unix_ms: now - 1_000,
            valid_until_unix_ms: now + 60_000,
        });
        m.routes[1].known_exhausted = true;
        m
    }

    #[tokio::test]
    async fn weekly_only_recovery_beats_sticky_metered_key_and_survives_restart()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let store = TenantStore::for_tenant(
            root.path(),
            jcode_serverless::TenantId::remote("weekly-only")?,
        )?;
        let now = now_unix_ms();
        let mut manifest = personal_manifest(now);
        // Pre-reason gateway writer: six days into a weekly plan denial.
        let old = serde_json::json!({"version":1, "unavailable":[
            ["openai", "openai:personal", now+36_000_000, now-6*86_400_000],
            ["openai", "openai:work", now+120_000, now-10_000]
        ], "sticky":{"openai":"openai-api"}});
        store.write_scoped(HEALTH_PATH, &serde_json::to_vec(&old)?)?;
        let health = Health::Shared(store.clone());
        let initial = health.read().await?;
        assert_eq!(
            keys(initial.candidates(&manifest, "openai", now).unwrap()),
            ["openai-api"]
        );
        manifest.routes[0].masked_email = Some("p***l@example.test".into());
        assert_eq!(
            mobile_oauth(&store, &manifest, "openai")?,
            Some(MobileAccountPreview::OAuth(Some(
                "p***l@example.test".into()
            )))
        );
        let fresh = health.reconcile(Some(&manifest), "openai").await?;
        assert_eq!(
            keys(fresh.candidates(&manifest, "openai", now).unwrap()),
            ["openai:personal", "openai-api"]
        );
        assert_eq!(
            fresh.sticky["openai"], "openai-api",
            "a probe is not a serving receipt"
        );
        manifest.routes[0].set_quota(jcode_provider_core::AccountQuota::Unknown);
        manifest.routes[1].known_exhausted = false;
        let restarted = Health::Shared(store.clone()).read().await?;
        assert!(restarted.ready(&manifest.routes[0], now));
        assert!(!restarted.ready(&manifest.routes[1], now));
        assert!(restarted.ready(&manifest.routes[1], now + 120_000));
        let saved: serde_json::Value = serde_json::from_slice(&store.read_scoped(HEALTH_PATH)?)?;
        assert_eq!(
            saved["unavailable"],
            serde_json::json!([old["unavailable"][1]])
        );
        Ok(())
    }

    #[tokio::test]
    async fn later_probe_only_clears_older_quota_not_overlapping_or_newer_failures()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let store =
            TenantStore::for_tenant(root.path(), jcode_serverless::TenantId::remote("dated")?)?;
        let now = now_unix_ms();
        let manifest = personal_manifest(now);
        let route = &manifest.routes[0];
        let state = Health::Shared(store.clone());
        let reset = now + 86_400_000;
        let cooldown = now + 120_000;
        state
            .update(|s| {
                s.mark_exhausted(route, reset, now - 3_000);
                s.mark_unavailable(route, cooldown, now - 500);
            })
            .await?;
        let saved: serde_json::Value = serde_json::from_slice(&store.read_scoped(HEALTH_PATH)?)?;
        assert_eq!(saved["unavailable"][0][2], reset);
        assert_eq!(saved["unavailable"][0][3], now - 500);
        assert_eq!(saved["quota_resets"][0][2], reset);
        let other = Health::Shared(store.clone());
        let live = other.reconcile(Some(&manifest), "openai").await?;
        assert_eq!(live.admission(route, now), AccountAdmission::CoolingDown);
        assert!(state.read().await?.ready(route, cooldown));
        for failure in [now - 1_000, now - 200] {
            other
                .update(|s| s.mark_exhausted(route, reset, failure))
                .await?;
            let live = state.reconcile(Some(&manifest), "openai").await?;
            assert_eq!(live.admission(route, cooldown), AccountAdmission::Exhausted);
        }
        // A long, explicitly typed non-quota cooldown is never migrated by duration.
        other
            .update(|s| {
                s.mark_success(route, now);
                s.mark_unavailable(route, reset, now - 2_000);
            })
            .await?;
        let fresh = state.reconcile(Some(&manifest), "openai").await?;
        assert_eq!(
            fresh.admission(route, cooldown),
            AccountAdmission::CoolingDown
        );
        Ok(())
    }

    #[test]
    fn only_strictly_older_dated_denials_are_retired_after_evidence_expires() {
        use jcode_provider_core::AccountQuota;
        let now = 1_000_000;
        let mut m = personal_manifest(now);
        let mut state = RoutingState::default();
        assert!(state.recover(&m, "openai", now));
        assert!(!state.recover(&m, "openai", now));
        let route = &mut m.routes[0];
        let later = now + QuotaObservation::FRESH_MS;
        let reset = later + 10_000;
        let at = now - 1_000;
        for observed in [at - 1, at, at + 1] {
            route.set_quota_observation(QuotaObservation::Exhausted {
                observed_unix_ms: observed,
                reset_unix_ms: reset,
            });
            assert_eq!(state.ready(route, later), observed < at);
            assert_eq!(
                route.quota_after_recovery(later, Some(at)) == AccountQuota::Unknown,
                observed < at
            );
        }
        route.quota_observation = None;
        assert!(!state.ready(route, later), "legacy wall without provenance");
        route.set_quota(AccountQuota::Unknown);
        state.mark_exhausted(route, reset, at - 1);
        assert!(
            state.ready(route, later),
            "a delayed write cannot revive the denial"
        );
        state.mark_exhausted(route, reset, at);
        assert!(!state.ready(route, later));
    }

    #[test]
    fn stale_future_ambiguous_and_non_subscription_recovery_are_inert() {
        let now = 1_000_000;
        let mut m = personal_manifest(now);
        let mut state = RoutingState::default();
        state.mark_exhausted(&m.routes[0], now + 600_000, now - 400_000);
        for observed_unix_ms in [0, now - 300_000, now + 1] {
            m.routes[0].set_quota_observation(QuotaObservation::Headroom {
                observed_unix_ms,
                valid_until_unix_ms: now + 100,
            });
            assert!(!state.recover(&m, "openai", now));
        }
        m.routes[0].quota_observation = None;
        assert!(!state.recover(&m, "openai", now));
        let mut m = personal_manifest(now);
        assert!(!state.recover(&m, "anthropic", now));
        m.routes.push(m.routes[0].clone());
        assert!(!state.recover(&m, "openai", now));
        m.routes.pop();
        m.version += 1;
        assert!(!state.recover(&m, "openai", now));
        assert!(!state.healthy(&m.routes[0], now));
    }

    #[test]
    fn source_consent_is_bound_to_selected_stable_identity() {
        let state = RoutingState::default();
        let mut manifest = manifest();
        manifest.routes[1].auto_switch = false;
        let source = manifest.routes[1].account_key.clone();
        assert!(
            state
                .candidates_for_source(&manifest, "anthropic", &source, now_unix_ms())
                .is_none()
        );
        assert!(
            state
                .candidates_for_source(&manifest, "anthropic", "anthropic-api", now_unix_ms())
                .is_none()
        );
        manifest.routes[1].auto_switch = true;
        manifest.routes[1].known_exhausted = true;
        let routes = state
            .candidates_for_source(&manifest, "anthropic", &source, now_unix_ms())
            .unwrap();
        assert!(routes.iter().all(|route| route.account_key != source));
    }

    #[tokio::test]
    async fn durable_health_survives_restart_without_cross_tenant_state() {
        let root = tempfile::tempdir().unwrap();
        let store = |tenant| {
            jcode_serverless::TenantStore::for_tenant(
                root.path(),
                jcode_serverless::TenantId::remote(tenant).unwrap(),
            )
            .unwrap()
        };
        let a = store("durable-a");
        let b = store("durable-b");
        let state = Health::Shared(a.clone());
        let manifest = manifest();
        let now = now_unix_ms();
        state
            .update(|s| s.mark_success(&manifest.routes[1], now))
            .await
            .unwrap();
        state
            .update(|s| s.mark_unavailable(&manifest.routes[0], now + 300_000, now))
            .await
            .unwrap();
        let restarted = Health::Shared(a.clone()).read().await.unwrap();
        assert!(!restarted.ready(&manifest.routes[0], now));
        assert_eq!(
            keys(restarted.candidates(&manifest, "anthropic", now).unwrap())[0],
            "claude:1"
        );
        let other = Health::Shared(b).read().await.unwrap();
        assert!(other.ready(&manifest.routes[0], now));
        assert_eq!(other.sticky.len(), 0);
        let snapshot = String::from_utf8(a.read_scoped(HEALTH_PATH).unwrap()).unwrap();
        assert!(!snapshot.contains("secret"));
        assert!(!snapshot.contains("grant"));
    }

    #[test]
    fn plan_denials_do_not_outlive_resets_or_override_legacy_health() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let store =
            TenantStore::for_tenant(root.path(), jcode_serverless::TenantId::remote("timing")?)?;
        let m = manifest();
        let route = &m.routes[0];
        let now = now_unix_ms();
        let reset = now + 60_000;
        let cooldown = reset + 300_000;
        let mut health = RoutingState::default();
        health.mark_exhausted(route, reset, now);
        health.mark_unavailable(route, cooldown, now + 1);
        health.mark_success(route, now);
        health.save(&store)?;
        let mut health = RoutingState::load(&store)?;
        assert!(health.quota_exhausted(route, reset - 1));
        assert!(!health.quota_exhausted(&m.routes[1], now));
        assert!(!health.quota_exhausted(route, reset));
        assert!(!health.ready(route, reset));
        assert!(health.ready(route, cooldown));
        // A draining v1 writer can drop the new, optional reason. A reader
        // must honor the original tuple and not guess the reason from its age.
        let mut old: serde_json::Value = serde_json::from_slice(&store.read_scoped(HEALTH_PATH)?)?;
        old.as_object_mut().unwrap().remove("quota_resets");
        assert_eq!(old["unavailable"][0][2], cooldown);
        store.replace_scoped(HEALTH_PATH, &serde_json::to_vec(&old)?)?;
        let legacy = RoutingState::load(&store)?;
        assert!(!legacy.ready(route, now));
        assert!(!legacy.quota_exhausted(route, now));
        health.mark_success(route, now + 2);
        health.save(&store)?;
        let cleared = RoutingState::load(&store)?;
        assert!(!cleared.quota_exhausted(route, now + 3));
        assert!(cleared.ready(route, now + 3));
        Ok(())
    }

    #[tokio::test]
    async fn malformed_durable_health_does_not_clear_existing_cooldowns() {
        let root = tempfile::tempdir().unwrap();
        let store = jcode_serverless::TenantStore::for_tenant(
            root.path(),
            jcode_serverless::TenantId::remote("bad-health").unwrap(),
        )
        .unwrap();
        let state = Health::Shared(store.clone());
        assert!(state.read().await.is_ok());
        store.write_scoped(HEALTH_PATH, b"not json").unwrap();
        assert!(state.read().await.is_err());
        assert!(
            state
                .update(|_| panic!("mutated malformed health"))
                .await
                .is_err()
        );
        assert_eq!(store.read_scoped(HEALTH_PATH).unwrap(), b"not json");
    }

    #[tokio::test]
    async fn overlapping_generations_apply_only_their_own_outcome() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let open = || -> anyhow::Result<_> {
            Ok(Health::Shared(TenantStore::for_tenant(
                root.path(),
                jcode_serverless::TenantId::remote("routing-overlap")?,
            )?))
        };
        let (old, new) = (open()?, open()?);
        let m = manifest();
        let account = &m.routes[0];
        let start = now_unix_ms();
        let until = start + 300_000;
        assert!(old.read().await?.ready(account, start));
        new.update(|s| s.mark_unavailable(account, until, start + 1))
            .await?;
        assert!(!old.read().await?.ready(account, start + 1));
        old.update(|s| s.mark_success(&m.routes[2], start)).await?;
        assert_eq!(
            keys(
                new.read()
                    .await?
                    .candidates(&m, "anthropic", start + 1)
                    .unwrap()
            ),
            ["claude:2", "claude:1"]
        );
        old.update(|s| s.mark_success(account, start)).await?;
        old.update(|s| s.mark_unavailable(&m.routes[1], until, start + 2))
            .await?;
        old.update(|s| s.mark_unavailable(account, start + 30_000, start + 3))
            .await?;
        new.update(|s| s.mark_success(account, start + 3)).await?;
        let current = open()?.read().await?;
        assert_eq!(
            keys(current.candidates(&m, "anthropic", until - 1).unwrap()),
            ["claude:2"]
        );
        assert!(current.ready(account, until));
        new.update(|s| s.mark_success(account, start + 4)).await?;
        old.update(|s| s.mark_success(&m.routes[2], start)).await?;
        let fresh = new.read().await?;
        assert!(fresh.ready(account, start + 5));
        assert!(!fresh.ready(&m.routes[1], start + 5));
        Ok(())
    }
    fn manifest() -> VaultRoutingManifest {
        VaultRoutingManifest {
            failover_enabled: true,
            routes: ["anthropic", "anthropic#2", "anthropic#3"]
                .into_iter()
                .enumerate()
                .map(|(i, slot)| VaultAccountRoute {
                    slot: slot.into(),
                    account_key: format!("claude:{i}"),
                    provider: "anthropic".into(),
                    priority: 1,
                    auto_switch: true,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }
    fn keys(routes: Vec<&VaultAccountRoute>) -> Vec<&str> {
        routes
            .into_iter()
            .map(|route| route.account_key.as_str())
            .collect()
    }

    #[test]
    fn mobile_preview_tracks_real_pool_health_and_manual_primary() -> anyhow::Result<()> {
        use MobileAccountPreview::{ApiKey, OAuth};
        let root = tempfile::tempdir()?;
        let store = TenantStore::for_tenant(
            root.path(),
            jcode_serverless::TenantId::remote("auth-preview")?,
        )?;
        let mut m = manifest();
        m.routes.truncate(2);
        let preview = |m: &VaultRoutingManifest| mobile_oauth(&store, m, "anthropic");
        let now = now_unix_ms();
        let mut state = RoutingState::default();
        // The primary slot and the last successful login are both work.
        // Neither beats a ready personal subscription, even on the same provider.
        m.routes[0].priority = 3;
        m.routes[0].masked_email = Some("w***k@work.test".into());
        m.routes[1].masked_email = Some("p***l@example.test".into());
        state.mark_success(&m.routes[0], now);
        state.save(&store)?;
        assert_eq!(preview(&m)?, Some(OAuth(m.routes[1].masked_email.clone())));
        m.routes[1].known_exhausted = true;
        assert_eq!(preview(&m)?, Some(OAuth(m.routes[0].masked_email.clone())));

        // Older snapshots can still report the method without an identity.
        let mut m = manifest();
        m.routes.truncate(2);
        m.routes[1].account_key = "anthropic-api".into();
        assert_eq!(preview(&m)?, Some(OAuth(None)));
        assert_eq!(mobile_oauth(&store, &m, "openai")?, None);
        state.mark_success(&m.routes[1], now);
        state.save(&store)?;
        assert_eq!(preview(&m)?, Some(ApiKey));
        m.routes[1].auto_switch = false;
        assert_eq!(preview(&m)?, Some(OAuth(None)));
        m.routes[1].auto_switch = true;
        state.mark_unavailable(&m.routes[1], now + 60_000, now);
        state.save(&store)?;
        assert_eq!(preview(&m)?, Some(OAuth(None)));
        m.routes[0].known_exhausted = true;
        assert_eq!(preview(&m)?, None, "no eligible pool member");
        m.routes.swap(0, 1);
        m.routes[0].slot = "anthropic".into();
        m.routes[0].auto_switch = false;
        m.routes[1].slot = "anthropic#2".into();
        m.routes[1].known_exhausted = false;
        assert_eq!(preview(&m)?, Some(ApiKey), "manual primary cannot rotate");
        m.routes[0].account_key = "unsupported".into();
        assert!(preview(&m).is_err());
        Ok(())
    }

    #[test]
    fn manual_source_api_opt_out_and_global_version_are_fail_closed() {
        let state = RoutingState::default();
        let mut m = manifest();
        m.routes[0].auto_switch = false;
        assert!(state.candidates(&m, "anthropic", 0).is_none());
        m.routes[0].auto_switch = true;
        m.routes[1].auto_switch = false;
        assert_eq!(
            keys(state.candidates(&m, "anthropic", 0).unwrap()),
            ["claude:0", "claude:2"]
        );
        m.failover_enabled = false;
        assert!(state.candidates(&m, "anthropic", 0).is_none());
        m.failover_enabled = true;
        m.version += 1;
        assert!(state.candidates(&m, "anthropic", 0).is_none());
    }
    #[test]
    fn rank_cooldown_exhaustion_sticky_and_reordered_slots() {
        let mut state = RoutingState::default();
        let mut m = manifest();
        m.routes[2].priority = 0;
        state.mark_success(&m.routes[1], 0);
        assert_eq!(
            keys(state.candidates(&m, "anthropic", 0).unwrap()),
            ["claude:2", "claude:1", "claude:0"]
        );
        state.mark_unavailable(&m.routes[2], 100, 0);
        m.routes[0].known_exhausted = true;
        assert_eq!(
            keys(state.candidates(&m, "anthropic", 99).unwrap()),
            ["claude:1"]
        );
        assert_eq!(
            keys(state.candidates(&m, "anthropic", 100).unwrap()),
            ["claude:2", "claude:1"]
        );
        m.routes[2].unavailable_until_unix_ms = Some(101);
        assert_eq!(
            keys(state.candidates(&m, "anthropic", 100).unwrap()),
            ["claude:1"]
        );
        // Swap only slot positions, not account identity.
        m.routes[1].slot = "anthropic#3".into();
        m.routes[2].slot = "anthropic#2".into();
        assert_eq!(
            keys(state.candidates(&m, "anthropic", 99).unwrap()),
            ["claude:1"]
        );
        assert!(
            RoutingState::default()
                .candidates(&m, "openai", 0)
                .is_none()
        );
    }
    #[test]
    fn rotation_respects_rank_and_never_crosses_provider() {
        let state = RoutingState::default();
        let mut m = manifest();
        m.routes[2].priority = 2;
        let mut routes = state.candidates(&m, "anthropic", 0).unwrap();
        state.rotate_after(&mut routes, "claude:0");
        assert_eq!(keys(routes), ["claude:1", "claude:0", "claude:2"]);
        m.routes[1].provider = "openai".into();
        assert_eq!(
            keys(state.candidates(&m, "anthropic", 0).unwrap()),
            ["claude:0", "claude:2"]
        );
    }

    #[test]
    fn unrelated_duplicate_identities_do_not_disable_selected_provider() {
        let state = RoutingState::default();
        let mut m = manifest();
        for slot in ["gemini", "gemini#2"] {
            m.routes.push(VaultAccountRoute {
                slot: slot.into(),
                provider: "gemini".into(),
                account_key: "gemini".into(),
                ..Default::default()
            });
        }
        assert_eq!(state.candidates(&m, "anthropic", 0).unwrap().len(), 3);
        m.routes[1].account_key = m.routes[0].account_key.clone();
        assert!(state.candidates(&m, "anthropic", 0).is_none());
    }

    #[test]
    fn older_success_cannot_clear_newer_or_same_millisecond_failure() {
        let mut state = RoutingState::default();
        let m = manifest();
        let route = &m.routes[0];
        state.mark_unavailable(route, 100, 20);
        state.mark_success(route, 10);
        assert!(!state.ready(route, 30));
        state.mark_success(route, 20);
        assert!(!state.ready(route, 30));
        state.mark_success(route, 21);
        assert!(state.ready(route, 30));
        // Another tenant's state is independent, even with identical keys.
        let tenant_b = RoutingState::default();
        state.mark_unavailable(route, 100, 40);
        assert!(tenant_b.ready(route, 50));
        assert!(!state.ready(route, 50));
    }
}
