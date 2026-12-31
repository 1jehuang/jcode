//! Shared last-mile authorization, imported directly by the hosted Kani harness.
//! Identity and time are supplied by trusted adapters, never by tool arguments.
use crate::isolation::{owns_session, valid_remote};

pub(super) const GRANT_TTL_SECS: u64 = 3600;

pub(super) fn authenticated(expected: &str, verified: Option<&str>) -> bool {
    valid_remote(expected.as_bytes()) && verified == Some(expected)
}

pub(super) struct Turn<'a> {
    pub tenant: &'a str,
    pub session: &'a str,
    pub live: bool,
    pub expires: u64,
}

impl Turn<'_> {
    pub fn active(&self, now: u64) -> bool {
        self.live && now < self.expires && valid_remote(self.tenant.as_bytes())
    }

    /// Sample the current turn *after* the independent account check. Never
    /// revive a lapsed lease or stack another hour on its unused lifetime.
    pub fn renewed_device_expiry(&self, verified: Option<&str>, now: u64) -> Option<u64> {
        let next = now.checked_add(GRANT_TTL_SECS)?;
        (self.active(now) && authenticated(self.tenant, verified) && next > self.expires)
            .then_some(next)
    }

    pub fn same(&self, other: &Self, same_request: bool) -> bool {
        same_request && owns_session(self.tenant, self.session, other.tenant, other.session)
    }

    pub fn permits_selection(&self, env_allowed: bool, current: bool, now: u64) -> bool {
        env_allowed && current && self.active(now)
    }

    pub fn permits_device(&self, in_scope: bool, connected: bool, now: u64) -> bool {
        in_scope && connected && self.active(now)
    }
}
