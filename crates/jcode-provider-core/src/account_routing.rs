//! Credential-free account routing shared by local and serverless runtimes.
//!
//! Membership is an explicit input. Sorting must never enroll a manual account
//! or infer consent to use a metered API credential from its provider name.

mod health;
pub use health::{
    AccountAdmission, AccountBlock, AccountEvent, AccountHealth, AccountQuota, QuotaObservation,
};

use serde::{Deserialize, Serialize};

/// Account-qualified OAuth method, preserving the case-sensitive saved label.
pub fn oauth_account_label(method: &str) -> Option<&str> {
    let (base, label) = method.trim().split_once('@')?;
    if !matches!(base, "claude-oauth" | "openai-oauth")
        || label.is_empty()
        || label.contains([':', '@'])
        || label.chars().any(char::is_control)
    {
        return None;
    }
    Some(label)
}

pub const VAULT_ROUTING_MANIFEST_VERSION: u32 = 1;

/// The same two redacted forms are allowed on a computer's usage report
/// and a Cloud preview. A mask is never a routing key or proof of identity.
pub fn valid_masked_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    let visible = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '+');
    value.chars().count() <= 254
        && !domain.is_empty()
        && domain
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-'))
        && match local.chars().collect::<Vec<_>>().as_slice() {
            [first, '*'] => visible(*first),
            [first, '*', '*', '*', last] => visible(*first) && visible(*last),
            _ => false,
        }
}

fn optional_mask<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value
        .as_str()
        .filter(|s| valid_masked_email(s))
        .map(str::to_owned))
}

/// Ordered routing metadata, never credential material. Unknown versions must
/// be rejected by consumers rather than interpreted as permission to fail over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultRoutingManifest {
    pub version: u32,
    pub failover_enabled: bool,
    /// Caller/user order breaks ties between equally ranked routes.
    pub routes: Vec<VaultAccountRoute>,
}

impl Default for VaultRoutingManifest {
    fn default() -> Self {
        Self {
            version: VAULT_ROUTING_MANIFEST_VERSION,
            failover_enabled: false,
            routes: Vec::new(),
        }
    }
}

/// A vault slot's local pool policy and cached health, without secrets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultAccountRoute {
    pub slot: String,
    pub account_key: String,
    pub provider: String,
    /// Optional display hint only. Legacy or malformed hints leave the route usable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_mask"
    )]
    pub masked_email: Option<String>,
    pub priority: u32,
    /// Effective pool membership, including exclusions. False is fail-closed,
    /// especially for metered API keys that require explicit user enrollment.
    pub auto_switch: bool,
    pub known_exhausted: bool,
    pub known_available: bool,
    /// A runtime cooldown can be much shorter than a weekly limit. Legacy
    /// undated exhaustion stays binding until the next sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_reset_unix_ms: Option<u64>,
    pub unavailable_until_unix_ms: Option<u64>,
    /// Optional, additive v1 metadata. Legacy booleans still express eligibility
    /// for old readers, but can never be used as evidence of quota recovery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_observation: Option<QuotaObservation>,
}

impl VaultAccountRoute {
    pub fn quota_at(&self, now_unix_ms: u64) -> AccountQuota {
        if self.known_exhausted {
            if self
                .quota_reset_unix_ms
                .is_some_and(|until| until <= now_unix_ms)
            {
                return AccountQuota::Unknown;
            }
            AccountQuota::Exhausted {
                reset_unix_ms: self.quota_reset_unix_ms,
            }
        } else if self.known_available
            && self.quota_observation.is_none_or(|sample| {
                sample.valid_at(now_unix_ms) && sample.quota() == AccountQuota::Headroom
            })
        {
            AccountQuota::Headroom
        } else {
            AccountQuota::Unknown
        }
    }

    pub fn set_quota(&mut self, quota: AccountQuota) {
        self.quota_observation = None;
        self.known_available = quota == AccountQuota::Headroom;
        self.known_exhausted = matches!(quota, AccountQuota::Exhausted { .. });
        self.quota_reset_unix_ms = match quota {
            AccountQuota::Exhausted { reset_unix_ms } => reset_unix_ms,
            _ => None,
        };
    }

    pub fn set_quota_observation(&mut self, sample: QuotaObservation) {
        self.set_quota(sample.quota());
        self.quota_observation = Some(sample);
    }

    pub fn rank_at(&self, now: u64) -> (u32, bool) {
        account_routing_rank(self.priority, self.quota_at(now) == AccountQuota::Headroom)
    }

    /// Only a named OpenAI OAuth account can receive a local quota observation.
    /// Never project a slot number, an API key, or a different provider's data.
    pub fn openai_login(&self) -> bool {
        self.provider == "openai"
            && self
                .account_key
                .strip_prefix("openai:")
                .is_some_and(|label| {
                    !label.trim().is_empty()
                        && label != "default"
                        && !label.contains([':', '@'])
                        && !label.chars().any(char::is_control)
                })
    }

    pub fn recovery_at(&self, now: u64) -> Option<u64> {
        let sample = self.quota_observation?;
        (self.openai_login()
            && self.quota_at(now) == AccountQuota::Headroom
            && sample.valid_at(now)
            && sample.quota() == AccountQuota::Headroom)
            .then_some(sample.observed())
    }

    /// A vault snapshot may be much older than a long-lived relay. Once a
    /// later positive observation was accepted while fresh, expiration loses
    /// its ranking bonus, not the fact that an earlier wall was retired.
    pub fn quota_after_recovery(&self, now: u64, recovered: Option<u64>) -> AccountQuota {
        let quota = self.quota_at(now);
        if self.openai_login()
            && matches!(quota, AccountQuota::Exhausted { .. })
            && let Some(denial) = self.quota_observation
            && denial.valid_at(now)
            && denial.quota() == quota
            && recovered.is_some_and(|at| denial.observed() < at && at <= now)
        {
            return AccountQuota::Unknown;
        }
        quota
    }

    /// Overlay only health on a validated vault identity. Equal timestamps
    /// favor denials. Never erase an undated legacy wall or a separate cooldown.
    pub fn apply_turn_quota(&mut self, sample: QuotaObservation, now: u64) {
        if !self.openai_login() || !sample.valid_at(now) {
            return;
        }
        let current = self.quota_observation;
        if current.is_some_and(|old| old.observed() > sample.observed()) {
            return;
        }
        if self.quota_exhausted_at(now) {
            match sample {
                QuotaObservation::Headroom { .. }
                    if !current.is_some_and(|old| {
                        old.quota() == self.quota_at(now) && old.observed() < sample.observed()
                    }) =>
                {
                    return;
                }
                QuotaObservation::Exhausted {
                    observed_unix_ms,
                    reset_unix_ms,
                } => {
                    // A shorter overlapping denial must still advance the
                    // observation barrier. Never date an undated legacy wall.
                    let Some(old) = current
                        .filter(|old| old.valid_at(now) && old.quota() == self.quota_at(now))
                    else {
                        return;
                    };
                    if let QuotaObservation::Exhausted {
                        reset_unix_ms: until,
                        ..
                    } = old
                    {
                        self.set_quota_observation(QuotaObservation::Exhausted {
                            observed_unix_ms,
                            reset_unix_ms: reset_unix_ms.max(until),
                        });
                        return;
                    }
                }
                _ => {}
            }
        }
        self.set_quota_observation(sample);
    }

    pub fn quota_exhausted_at(&self, now_unix_ms: u64) -> bool {
        matches!(self.quota_at(now_unix_ms), AccountQuota::Exhausted { .. })
    }

    pub fn available_at(&self, now_unix_ms: u64) -> bool {
        AccountHealth::default().admission(
            self.quota_at(now_unix_ms),
            self.unavailable_until_unix_ms,
            now_unix_ms,
        ) == AccountAdmission::Ready
    }

    /// Unknown usage remains eligible. Never change membership on reset.
    pub fn eligible_for_failover(&self, now_unix_ms: u64) -> bool {
        self.auto_switch && self.available_at(now_unix_ms)
    }
}

impl VaultRoutingManifest {
    /// Eligible automatic routes in the same stable order as the local pool.
    /// Explicitly selected manual routes are handled separately by callers.
    pub fn ordered_failover_routes(&self, now_unix_ms: u64) -> Vec<&VaultAccountRoute> {
        if !self.failover_enabled || self.version != VAULT_ROUTING_MANIFEST_VERSION {
            return Vec::new();
        }
        let mut routes: Vec<_> = self
            .routes
            .iter()
            .filter(|route| route.eligible_for_failover(now_unix_ms))
            .collect();
        order_account_candidates(&mut routes, |route| route.rank_at(now_unix_ms));
        routes
    }
}

/// Priority wins first, then cached known health, then stable caller order.
pub fn account_routing_rank(priority: u32, known_available: bool) -> (u32, bool) {
    (priority, !known_available)
}

/// Stable cached sorting also ensures expensive local health/plan probes are
/// performed at most once per candidate for each ordering operation.
pub fn order_account_candidates<T, K: Ord>(candidates: &mut [T], rank: impl FnMut(&T) -> K) {
    candidates.sort_by_cached_key(rank);
}

/// Cycle after the current candidate, then restore rank ordering. This keeps
/// round-robin behavior inside each rank without promoting lower-tier keys.
pub fn rotate_account_candidates<T, K: Ord>(
    candidates: &mut [T],
    current_position: Option<usize>,
    rank: impl FnMut(&T) -> K,
) {
    if let Some(position) = current_position.filter(|position| *position < candidates.len()) {
        candidates.rotate_left(position + 1);
    }
    order_account_candidates(candidates, rank);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_and_rotation_match_legacy_for_every_small_rank_assignment() {
        // Exhaustively exercise stable ties, tier ordering, unknown/healthy
        // usage and every current position, including missing current.
        for mask in 0..256_u32 {
            let original: Vec<_> = (0..4)
                .map(|i| (i, ((mask >> (i * 2)) & 1, (mask >> (i * 2 + 1)) & 1 != 0)))
                .collect();
            let rank = |entry: &(u32, (u32, bool))| account_routing_rank(entry.1.0, entry.1.1);
            let mut ordered = original.clone();
            order_account_candidates(&mut ordered, rank);
            let mut legacy_ordered = original;
            legacy_ordered.sort_by_cached_key(rank);
            assert_eq!(ordered, legacy_ordered);
            for position in [None, Some(0), Some(1), Some(2), Some(3)] {
                let mut expected = ordered.clone();
                if let Some(position) = position {
                    expected.rotate_left(position + 1);
                }
                expected.sort_by_cached_key(rank);
                let mut actual = ordered.clone();
                rotate_account_candidates(&mut actual, position, rank);
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn recovery_is_dated_scoped_and_independent_of_consent_or_transport() {
        use QuotaObservation::{Exhausted, Headroom};
        let mut route = VaultAccountRoute {
            provider: "openai".into(),
            account_key: "openai:personal".into(),
            unavailable_until_unix_ms: Some(144),
            priority: 2,
            ..Default::default()
        };
        route.set_quota_observation(Exhausted {
            observed_unix_ms: 50,
            reset_unix_ms: 300,
        });
        let recovered = |at| Headroom {
            observed_unix_ms: at,
            valid_until_unix_ms: 160,
        };
        for at in [0, 49, 50, 101] {
            route.apply_turn_quota(recovered(at), 100);
            assert!(route.quota_exhausted_at(100));
        }
        let mut undated = route.clone();
        undated.quota_observation = None;
        undated.apply_turn_quota(recovered(95), 100);
        assert!(undated.quota_exhausted_at(100));
        route.apply_turn_quota(recovered(95), 100);
        assert_eq!(route.recovery_at(100), Some(95));
        assert!(!route.available_at(100));
        assert!(route.available_at(144));
        assert!(!route.eligible_for_failover(144));
        assert_eq!(route.rank_at(159), (2, false));
        assert_eq!(route.rank_at(160), (2, true));
        assert_eq!(route.recovery_at(160), None);
        route.apply_turn_quota(
            Exhausted {
                observed_unix_ms: 94,
                reset_unix_ms: 300,
            },
            100,
        );
        assert!(!route.quota_exhausted_at(100));
        route.apply_turn_quota(
            Exhausted {
                observed_unix_ms: 95,
                reset_unix_ms: 300,
            },
            100,
        );
        assert!(route.quota_exhausted_at(100));
        for key in [
            "openai-api",
            "openai",
            "openai:default",
            "openai:",
            "claude:personal",
        ] {
            route.account_key = key.into();
            route.apply_turn_quota(recovered(99), 100);
            assert!(route.quota_exhausted_at(100));
        }
        assert!(
            !Headroom {
                observed_unix_ms: 1,
                valid_until_unix_ms: u64::MAX
            }
            .valid_at(300_001)
        );
        assert!(
            !Exhausted {
                observed_unix_ms: 1,
                reset_unix_ms: u64::MAX
            }
            .valid_at(100)
        );
    }

    #[test]
    fn manifest_defaults_and_roundtrip_are_fail_closed() {
        let manifest: VaultRoutingManifest = serde_json::from_str("{}").unwrap();
        assert_eq!(manifest, VaultRoutingManifest::default());
        assert!(manifest.ordered_failover_routes(0).is_empty());
        let route: VaultAccountRoute = serde_json::from_str(r#"{"slot":"api"}"#).unwrap();
        assert!(!route.eligible_for_failover(0));
        assert_eq!(
            serde_json::from_str::<VaultAccountRoute>(&serde_json::to_string(&route).unwrap())
                .unwrap(),
            route
        );
    }

    #[test]
    fn quota_reset_is_independent_of_transport_cooldown_and_consent() {
        let mut route: VaultAccountRoute = serde_json::from_str(
            r#"{"auto_switch":true,"known_exhausted":true,"unavailable_until_unix_ms":100}"#,
        )
        .unwrap();
        assert!(!route.available_at(100));
        route.quota_reset_unix_ms = Some(200);
        assert!(!route.eligible_for_failover(199));
        assert!(route.eligible_for_failover(200));
        route.unavailable_until_unix_ms = Some(300);
        assert!(!route.available_at(200));
        route.auto_switch = false;
        assert!(route.available_at(300));
        assert!(!route.eligible_for_failover(300));
    }

    #[test]
    fn manifest_applies_membership_health_cooldown_and_version() {
        let route = |slot: &str, priority, known_available| VaultAccountRoute {
            slot: slot.into(),
            priority,
            known_available,
            auto_switch: true,
            ..Default::default()
        };
        let mut manifest = VaultRoutingManifest {
            failover_enabled: true,
            routes: vec![
                route("unknown", 1, false),
                route("healthy", 1, true),
                route("priority", 0, false),
                route("manual-api", 0, true),
                route("exhausted", 0, true),
                route("cooldown", 0, true),
            ],
            ..Default::default()
        };
        manifest.routes[3].auto_switch = false;
        manifest.routes[4].known_exhausted = true;
        manifest.routes[5].unavailable_until_unix_ms = Some(101);
        let slots = |m: &VaultRoutingManifest, now| {
            m.ordered_failover_routes(now)
                .iter()
                .map(|r| r.slot.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(slots(&manifest, 100), ["priority", "healthy", "unknown"]);
        assert_eq!(
            slots(&manifest, 101),
            ["cooldown", "priority", "healthy", "unknown"]
        );
        manifest.version += 1;
        assert!(manifest.ordered_failover_routes(101).is_empty());
    }
}
