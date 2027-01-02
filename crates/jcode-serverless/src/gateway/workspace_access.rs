//! Shared last-mile authorization, imported directly by the hosted Kani harness.
//! Identity and time are supplied by trusted adapters, never by tool arguments.
use crate::isolation::{owns_session, valid_remote};
use std::net::{IpAddr, Ipv4Addr};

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

    pub fn permits_guest(&self, guest_owner: &str, guest_session: &str, now: u64) -> bool {
        self.active(now) && owns_session(self.tenant, self.session, guest_owner, guest_session)
    }

    pub fn permits_git(
        &self,
        guest: Guest<'_>,
        observed: Option<Ipv4Addr>,
        same_command: bool,
        now: u64,
    ) -> bool {
        same_command
            && observed == Some(guest.address)
            && self.permits_guest(guest.tenant, guest.session, now)
    }
}

pub(super) struct Guest<'a> {
    pub tenant: &'a str,
    pub session: &'a str,
    pub address: Ipv4Addr,
}

/// The dedicated public IPv4 comes from the authenticated sandbox broker.
/// Only the local TLS terminator may supply the single observed client address.
/// Never fall back to the bearer alone, the socket address, or a forwarded chain.
pub(super) fn guest_source(peer: IpAddr, forwarded: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
    if peer != IpAddr::V4(Ipv4Addr::LOCALHOST) && peer != IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
    {
        return None;
    }
    forwarded
}
