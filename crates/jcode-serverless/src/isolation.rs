// Pure hosted routing policy. Also compiled directly by verification/kani/isolation.rs.
pub fn valid_remote(id: &[u8]) -> bool {
    id != b"local" && valid_component(id)
}

pub fn valid_component(id: &[u8]) -> bool {
    !id.is_empty() && id.len() <= 128 && id.iter().all(|&b| valid_byte(b))
}

pub fn valid_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

// Expose ordered borrowed parts so the policy can be checked independently
// of allocation and the standard library's string copy implementation.
pub fn session_parts<'a>(tenant: &'a str, session: &'a str) -> [&'a str; 3] {
    [tenant, "::", session]
}

pub fn credential_key(tenant: &str, provider: &str) -> (String, String) {
    (tenant.to_owned(), provider.to_owned())
}

pub fn turn_key(tenant: &str, session: &str, token: &str) -> (String, String, String) {
    (tenant.to_owned(), session.to_owned(), token.to_owned())
}

pub fn owns_session(tenant: &str, session: &str, saved_tenant: &str, saved_session: &str) -> bool {
    tenant == saved_tenant && session == saved_session
}

/// Only the lease owner can discard expired state or redeem a receipt.
#[derive(Debug, PartialEq, Eq)]
pub enum Handoff {
    Reject,
    DiscardExpired,
    Resume,
}

pub fn handoff(
    owner_matches: bool,
    expired: bool,
    same_turn: bool,
    receipt_matches: Option<bool>,
    request_matches: bool,
) -> Handoff {
    if !owner_matches {
        return Handoff::Reject;
    }
    if expired {
        if receipt_matches.is_none() && !same_turn {
            return Handoff::DiscardExpired;
        }
    } else if same_turn && receipt_matches == Some(true) && request_matches {
        return Handoff::Resume;
    }
    Handoff::Reject
}
