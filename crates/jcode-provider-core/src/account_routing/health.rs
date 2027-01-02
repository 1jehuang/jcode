//! The local and hosted routers use the same transitions. Local observations
//! use a monotonic clock, durable hosted observations use Unix milliseconds.
//! A probe can disprove a plan denial, not an auth or transport failure.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AccountQuota {
    #[default]
    Unknown,
    Headroom,
    Exhausted {
        reset_unix_ms: Option<u64>,
    },
}

impl AccountQuota {
    /// Only ordinary windows count. A rounded full bar loses the health
    /// tie-break, but only an enforced limit makes a login ineligible.
    pub fn from_windows(
        enforced: bool,
        reset_unix_ms: Option<u64>,
        five_hour: Option<f32>,
        seven_day: Option<f32>,
    ) -> Self {
        if enforced {
            return Self::Exhausted { reset_unix_ms };
        }
        let mut windows = [five_hour, seven_day].into_iter().flatten().peekable();
        if windows.peek().is_some() && windows.all(|r| (0.0..0.99).contains(&r)) {
            Self::Headroom
        } else {
            Self::Unknown
        }
    }
}

/// A dated observation of *ordinary subscription quota*, never a credential,
/// usage report, or authorization to change accounts. Both wire paths use the
/// original probe time, not the time of an upload, cache hit, or handoff.
#[derive(Debug, Copy, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum QuotaObservation {
    Headroom {
        observed_unix_ms: u64,
        valid_until_unix_ms: u64,
    },
    Exhausted {
        observed_unix_ms: u64,
        reset_unix_ms: u64,
    },
}

impl QuotaObservation {
    pub const FRESH_MS: u64 = 300_000;
    pub const MAX_RESET_MS: u64 = 32 * 86_400_000;

    pub fn observed(self) -> u64 {
        match self {
            Self::Headroom {
                observed_unix_ms, ..
            }
            | Self::Exhausted {
                observed_unix_ms, ..
            } => observed_unix_ms,
        }
    }

    pub fn quota(self) -> AccountQuota {
        match self {
            Self::Headroom { .. } => AccountQuota::Headroom,
            Self::Exhausted { reset_unix_ms, .. } => AccountQuota::Exhausted {
                reset_unix_ms: Some(reset_unix_ms),
            },
        }
    }

    pub fn valid_at(self, now: u64) -> bool {
        let observed = self.observed();
        if observed == 0 || observed > now {
            return false;
        }
        match self {
            Self::Headroom {
                valid_until_unix_ms,
                ..
            } => now < valid_until_unix_ms && now - observed < Self::FRESH_MS,
            Self::Exhausted { reset_unix_ms, .. } => {
                now < reset_unix_ms && reset_unix_ms - observed <= Self::MAX_RESET_MS
            }
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AccountAdmission {
    Ready,
    Exhausted,
    CoolingDown,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AccountBlock<T> {
    pub observed: T,
    pub until: T,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AccountEvent<T> {
    QuotaDenied(AccountBlock<T>),
    Cooldown(AccountBlock<T>),
    QuotaRecovered { probe_started: T },
    Accepted { request_started: T },
    Expire { now: T },
}

/// Independent blockers can overlap. A single maximum deadline cannot
/// describe which part of it a newer successful quota probe may retire.
#[derive(Debug, Copy, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AccountHealth<T> {
    pub quota: Option<AccountBlock<T>>,
    pub cooldown: Option<AccountBlock<T>>,
}

impl<T> Default for AccountHealth<T> {
    fn default() -> Self {
        Self {
            quota: None,
            cooldown: None,
        }
    }
}

impl<T: Copy + Ord> AccountHealth<T> {
    /// A late request success must not set affinity or clear a newer denial.
    /// Equal timestamps are ambiguous and always favor the denial.
    pub fn transition(&mut self, event: AccountEvent<T>) -> bool {
        use AccountEvent::*;
        match event {
            QuotaDenied(block) | Cooldown(block) => {
                if block.until <= block.observed {
                    return false;
                }
                let slot = if matches!(event, QuotaDenied(_)) {
                    &mut self.quota
                } else {
                    &mut self.cooldown
                };
                *slot = Some(match *slot {
                    Some(previous) => AccountBlock {
                        observed: previous.observed.max(block.observed),
                        until: previous.until.max(block.until),
                    },
                    None => block,
                });
            }
            QuotaRecovered { probe_started } => {
                if self
                    .quota
                    .is_none_or(|block| block.observed >= probe_started)
                {
                    return false;
                }
                self.quota = None;
            }
            Accepted { request_started } => {
                if [self.quota, self.cooldown]
                    .into_iter()
                    .flatten()
                    .any(|b| b.observed >= request_started)
                {
                    return false;
                }
                *self = Self::default();
            }
            Expire { now } => {
                self.quota = self.quota.filter(|b| b.until > now);
                self.cooldown = self.cooldown.filter(|b| b.until > now);
            }
        }
        true
    }

    /// Manifest and live state are independent. A recovery never overrides
    /// an active block supplied by the other side of the handoff.
    pub fn admission(
        mut self,
        quota: AccountQuota,
        cooldown: Option<T>,
        now: T,
    ) -> AccountAdmission {
        self.transition(AccountEvent::Expire { now });
        if self.quota.is_some() || matches!(quota, AccountQuota::Exhausted { .. }) {
            AccountAdmission::Exhausted
        } else if self.cooldown.is_some() || cooldown.is_some_and(|until| until > now) {
            AccountAdmission::CoolingDown
        } else {
            AccountAdmission::Ready
        }
    }

    pub fn until(&self) -> Option<T> {
        self.quota
            .map(|b| b.until)
            .max(self.cooldown.map(|b| b.until))
    }

    pub fn latest_failure(&self) -> Option<T> {
        self.quota
            .map(|b| b.observed)
            .max(self.cooldown.map(|b| b.observed))
    }
}

#[cfg(test)]
mod tests {
    use super::{AccountAdmission::*, AccountBlock, AccountEvent::*, AccountHealth, AccountQuota};

    #[test]
    fn weekly_only_and_incomplete_limits_are_distinct_from_denials() {
        use AccountQuota::*;
        for (five, week, expected) in [
            (None, Some(0.03), Headroom),
            (None, None, Unknown),
            (Some(0.0), None, Headroom),
            (Some(1.0), Some(0.03), Unknown),
            (None, Some(0.99), Unknown),
            (Some(f32::NAN), Some(0.03), Unknown),
        ] {
            assert_eq!(
                AccountQuota::from_windows(false, None, five, week),
                expected
            );
            assert_eq!(
                AccountQuota::from_windows(true, Some(9), five, week),
                Exhausted {
                    reset_unix_ms: Some(9)
                }
            );
        }
    }

    #[test]
    fn only_later_recovery_retires_quota_and_never_a_concurrent_cooldown() {
        for probe_started in [9, 10, 11, 13] {
            for reversed in [true, false] {
                let mut state = AccountHealth::default();
                let mut events = [
                    QuotaDenied(AccountBlock {
                        observed: 10,
                        until: 120,
                    }),
                    Cooldown(AccountBlock {
                        observed: 12,
                        until: 30,
                    }),
                ];
                if reversed {
                    events.reverse();
                }
                for event in events {
                    state.transition(event);
                }
                assert!(!state.transition(Accepted {
                    request_started: 12
                }));
                assert_eq!(
                    state.transition(QuotaRecovered { probe_started }),
                    probe_started > 10
                );
                let at = |now| state.admission(AccountQuota::Headroom, None, now);
                assert_eq!(
                    at(29),
                    if probe_started > 10 {
                        CoolingDown
                    } else {
                        Exhausted
                    }
                );
                assert_eq!(at(30), if probe_started > 10 { Ready } else { Exhausted });
                assert_eq!(at(120), Ready);
                assert!(state.transition(Accepted {
                    request_started: 14
                }));
                assert_eq!(state.until(), None);
                assert_eq!(
                    state.admission(AccountQuota::Unknown, Some(31), 30),
                    CoolingDown
                );
            }
        }
    }
}
