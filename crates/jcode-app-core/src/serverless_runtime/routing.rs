//! Account-identity state shared by this tenant's provider instances. Vault slot
//! positions may change on every sync and are never persisted as identities.
use jcode_provider_core::{
    VAULT_ROUTING_MANIFEST_VERSION, VaultAccountRoute, VaultRoutingManifest, account_routing_rank,
    rotate_account_candidates,
};
use jcode_serverless::TenantStore;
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
    /// Deadline plus failure observation time. A request that started before
    /// that observation cannot clear it when its older success arrives late.
    unavailable_until: BTreeMap<(String, String), (u64, u64)>,
    /// A concurrent, longer transport cooldown must not extend a quota denial.
    quota_resets: BTreeMap<(String, String), u64>,
    sticky: BTreeMap<String, String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HealthSnapshot {
    version: u32,
    unavailable: Vec<(String, String, u64, u64)>,
    /// Older generations still enforce the full deadline in `unavailable`.
    /// An absent reason is a cooldown, not evidence of an exhausted plan.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    quota_resets: Vec<(String, String, u64)>,
    sticky: BTreeMap<String, String>,
}

const HEALTH_PATH: &str = "routing/account-health-v1.json";

/// Mobile can select a provider and a model, not an account. Preview the
/// same first attempt as complete_on_snapshot, including tenant cooldowns
/// and sticky ties. This is not a reservation or a serving receipt.
pub(super) fn mobile_oauth(
    store: &TenantStore,
    manifest: &VaultRoutingManifest,
    provider: &str,
) -> anyhow::Result<Option<bool>> {
    let health = RoutingState::load(store)?;
    let selected = match health.candidates(manifest, provider, now_unix_ms()) {
        Some(pool) => pool.into_iter().next(),
        None => manifest
            .routes
            .iter()
            .find(|r| r.provider == provider && r.slot == provider),
    };
    selected
        .map(|r| jcode_serverless::gateway::account_oauth_mode(provider, &r.account_key))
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
                        && snapshot.sticky.len() <= 64,
                    "tenant routing health snapshot too large"
                );
                let now = now_unix_ms();
                state.unavailable_until = snapshot
                    .unavailable
                    .into_iter()
                    .filter(|(_, _, until, _)| *until > now)
                    .map(|(provider, key, until, observed)| ((provider, key), (until, observed)))
                    .collect();
                for (provider, key, reset) in snapshot.quota_resets {
                    let account = (provider, key);
                    // A reason never adds or extends an eligibility deadline.
                    if reset > now
                        && state
                            .unavailable_until
                            .get(&account)
                            .is_some_and(|(until, _)| reset <= *until)
                    {
                        state.quota_resets.insert(account, reset);
                    }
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
        let snapshot = HealthSnapshot {
            version: 1,
            unavailable: self
                .unavailable_until
                .iter()
                .filter(|(_, (until, _))| *until > now)
                .map(|((provider, key), (until, observed))| {
                    (provider.clone(), key.clone(), *until, *observed)
                })
                .collect(),
            quota_resets: self
                .quota_resets
                .iter()
                .filter(|(_, reset)| **reset > now)
                .map(|((provider, key), reset)| (provider.clone(), key.clone(), *reset))
                .collect(),
            sticky: self.sticky.clone(),
        };
        anyhow::ensure!(
            snapshot.unavailable.len() <= 4096
                && snapshot.quota_resets.len() <= snapshot.unavailable.len()
                && snapshot.sticky.len() <= 64,
            "tenant routing health snapshot too large"
        );
        let bytes = serde_json::to_vec(&snapshot)?;
        store.replace_scoped(HEALTH_PATH, &bytes)
    }

    pub fn mark_unavailable(&mut self, route: &VaultAccountRoute, until: u64, observed_at: u64) {
        let deadline = self
            .unavailable_until
            .entry((route.provider.clone(), route.account_key.clone()))
            .or_default();
        deadline.0 = deadline.0.max(until);
        deadline.1 = deadline.1.max(observed_at);
    }

    pub fn mark_exhausted(&mut self, route: &VaultAccountRoute, reset: u64, observed_at: u64) {
        self.mark_unavailable(route, reset, observed_at);
        let deadline = self
            .quota_resets
            .entry((route.provider.clone(), route.account_key.clone()))
            .or_default();
        *deadline = (*deadline).max(reset);
    }

    pub fn quota_exhausted(&self, route: &VaultAccountRoute, now: u64) -> bool {
        route.quota_exhausted_at(now)
            || self
                .quota_resets
                .get(&(route.provider.clone(), route.account_key.clone()))
                .is_some_and(|reset| *reset > now)
    }

    pub fn mark_success(&mut self, route: &VaultAccountRoute, request_started_at: u64) {
        let key = (route.provider.clone(), route.account_key.clone());
        if self
            .unavailable_until
            .get(&key)
            .is_some_and(|(_, failed_at)| *failed_at >= request_started_at)
        {
            return;
        }
        self.sticky
            .insert(route.provider.clone(), route.account_key.clone());
        self.unavailable_until.remove(&key);
        self.quota_resets.remove(&key);
    }

    pub fn ready(&self, route: &VaultAccountRoute, now: u64) -> bool {
        route.auto_switch && self.healthy(route, now)
    }

    pub fn healthy(&self, route: &VaultAccountRoute, now: u64) -> bool {
        route.available_at(now)
            && self
                .unavailable_until
                .get(&(route.provider.clone(), route.account_key.clone()))
                .is_none_or(|(until, _)| *until <= now)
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
        let rank = |route: &&VaultAccountRoute| {
            account_routing_rank(route.priority, route.known_available)
        };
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
        jcode_provider_core::order_account_candidates(routes, |route| {
            account_routing_rank(route.priority, route.known_available)
        });
        let position = routes.iter().position(|route| route.account_key == current);
        rotate_account_candidates(routes, position, |route| {
            account_routing_rank(route.priority, route.known_available)
        });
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
    fn mobile_method_tracks_real_pool_health_and_manual_primary() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let store = TenantStore::for_tenant(
            root.path(),
            jcode_serverless::TenantId::remote("auth-preview")?,
        )?;
        let mut m = manifest();
        m.routes.truncate(2);
        m.routes[1].account_key = "anthropic-api".into();
        let preview = |m: &VaultRoutingManifest| mobile_oauth(&store, m, "anthropic");
        assert_eq!(preview(&m)?, Some(true));
        assert_eq!(mobile_oauth(&store, &m, "openai")?, None);
        let now = now_unix_ms();
        let mut state = RoutingState::default();
        state.mark_success(&m.routes[1], now);
        state.save(&store)?;
        assert_eq!(preview(&m)?, Some(false));
        m.routes[1].auto_switch = false;
        assert_eq!(preview(&m)?, Some(true));
        m.routes[1].auto_switch = true;
        state.mark_unavailable(&m.routes[1], now + 60_000, now);
        state.save(&store)?;
        assert_eq!(preview(&m)?, Some(true));
        m.routes[0].known_exhausted = true;
        assert_eq!(preview(&m)?, None, "no eligible pool member");
        m.routes.swap(0, 1);
        m.routes[0].slot = "anthropic".into();
        m.routes[0].auto_switch = false;
        m.routes[1].slot = "anthropic#2".into();
        m.routes[1].known_exhausted = false;
        assert_eq!(preview(&m)?, Some(false), "manual primary cannot rotate");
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
