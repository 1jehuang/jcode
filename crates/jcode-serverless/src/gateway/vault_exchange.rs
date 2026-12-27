//! One import, one authoritative acknowledgment. A dropped or malformed reply
//! may follow a committed upload. It is not permission to retry the request.
use super::vault_routes::ImportGuard;
use super::{GRANT_HEADER, HOSTED_NO_REPLAY, SecretString, default_provider};
use jcode_provider_core::VaultRoutingManifest;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

#[cfg(test)]
#[path = "legacy_proxy_tests.rs"]
mod legacy_proxy_tests;
#[cfg(test)]
#[path = "vault_exchange_tests.rs"]
mod tests;

#[derive(Debug, Clone, serde::Deserialize)]
pub struct AuthExchangeRequest {
    pub account_token: String,
    #[serde(default = "default_provider")]
    pub provider: String,
    /// Optional BYOK provider credentials imported from the user's local/cloud auth
    /// into the out-of-process AuthProxy vault. Never persisted in the gateway.
    #[serde(default)]
    pub credentials: HashMap<String, String>,
    /// Exact-slot OAuth refresh metadata, forwarded only to the isolated proxy.
    /// Never persisted in the gateway or included in client-facing diagnostics.
    #[serde(default)]
    pub oauth_credentials: HashMap<String, serde_json::Value>,
    #[serde(default)]
    pub routing: Option<jcode_provider_core::VaultRoutingManifest>,
    /// Account email, used to label this tenant in the operator dashboard.
    /// Never used for auth; purely cosmetic metadata stored in account.json.
    #[serde(default)]
    pub account_email: Option<String>,
}

/// Empty exchanges can reuse a stored vault or bootstrap sign-in. A nonempty
/// snapshot replaces the vault, so it must contain a runnable primary slot.
/// Reject before issuing a grant so interactive clients can boot locally.
pub fn validate_byok_snapshot(credentials: &HashMap<String, String>) -> anyhow::Result<()> {
    anyhow::ensure!(
        credentials.is_empty()
            || ["anthropic", "openai"].iter().any(|slot| {
                credentials
                    .get(*slot)
                    .is_some_and(|key| !key.trim().is_empty())
            }),
        "This vault has no Claude or OpenAI account. Update Jcode for worker-backed inference or run `jcode --no-serverless`."
    );
    Ok(())
}

impl AuthExchangeRequest {
    pub(super) fn vault_import_payload(&self) -> anyhow::Result<String> {
        match &self.routing {
            Some(routing) => Ok(serde_json::to_string(&serde_json::json!({
                "credentials": self.credentials,
                "routing": routing,
                "oauth_credentials": self.oauth_credentials,
            }))?),
            None => {
                anyhow::ensure!(
                    self.oauth_credentials.is_empty(),
                    "OAuth metadata requires exact account routing"
                );
                Ok(serde_json::to_string(&self.credentials)?)
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ImportFailure {
    CheckFailed,
    ActiveMove,
    IncompleteLogin,
    Unavailable,
    Rejected,
    Unconfirmed,
}

impl ImportFailure {
    pub(super) fn status(&self) -> &'static str {
        match self {
            Self::CheckFailed => "503 Service Unavailable",
            Self::ActiveMove | Self::IncompleteLogin => "409 Conflict",
            Self::Unavailable | Self::Rejected | Self::Unconfirmed => "502 Bad Gateway",
        }
    }

    pub(super) fn message(&self) -> String {
        match self {
            Self::CheckFailed => "Could not verify the active login order. No credentials changed.".into(),
            Self::ActiveMove => "Sign-in would move a login in use by a hosted turn. Keep the same login order or wait for the turn to finish. No credentials changed.".into(),
            Self::IncompleteLogin => "Sign-in is missing renewal data for a login in use by a hosted turn. Sync the full login or wait for the turn to finish. No credentials changed.".into(),
            Self::Unavailable => "auth proxy unreachable".into(),
            Self::Rejected => "vault import failed".into(),
            Self::Unconfirmed => format!(
                "{HOSTED_NO_REPLAY} account sync could not be confirmed. Check your saved logins before trying again."
            ),
        }
    }
}

#[derive(serde::Deserialize)]
struct ProxyRouting {
    routing: VaultRoutingManifest,
    routing_revision: u64,
    #[serde(default)]
    oauth_reorder_v1: bool,
    // An older proxy omits this field. Absence is not an empty set.
    oauth_slots_v1: Option<Vec<String>>,
}

/// The same gateway binary can be paired with an older standalone proxy.
/// Verify the current pair under the import gate, not from client metadata or
/// a previous generation's cache. Never fetch a credential to check a move.
async fn check_active_logins(
    client: &reqwest::Client,
    addr: &str,
    grant: &SecretString,
    req: &AuthExchangeRequest,
    guard: &ImportGuard<'_>,
) -> Result<(), ImportFailure> {
    use ImportFailure::{ActiveMove, CheckFailed};
    if guard.live_oauth.is_empty() {
        return Ok(());
    }
    let response = client
        .get(format!("http://{addr}/v1/vault/routing"))
        .header(GRANT_HEADER, grant.expose())
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .map_err(|_| CheckFailed)?;
    if response.status() != reqwest::StatusCode::OK
        || !matches!(response.content_length(), Some(1..=1_048_576))
    {
        return Err(CheckFailed);
    }
    let old: ProxyRouting = response.json().await.map_err(|_| CheckFailed)?;
    if old.routing_revision == 0 || crate::auth_proxy::validate_routes(&old.routing).is_err() {
        return Err(CheckFailed);
    }
    if let Some(slots) = &old.oauth_slots_v1 {
        let mut valid: HashSet<_> = old.routing.routes.iter().map(|r| &r.slot).collect();
        if slots.iter().any(|slot| !valid.remove(slot)) {
            return Err(CheckFailed);
        }
    }
    for new in &guard.live_oauth {
        let mut matches = old
            .routing
            .routes
            .iter()
            .filter(|r| r.provider == new.provider && r.account_key == new.account_key);
        let previous = matches.next().ok_or(CheckFailed)?;
        if matches.next().is_some() {
            return Err(CheckFailed);
        }
        // Same-slot imports also replace the entire renewal map. Consult the
        // *previous* slot, not the destination or a client capability claim.
        if !req.oauth_credentials.contains_key(&new.slot)
            && old
                .oauth_slots_v1
                .as_ref()
                .is_none_or(|slots| slots.contains(&previous.slot))
        {
            return Err(ImportFailure::IncompleteLogin);
        }
        if new.slot != previous.slot && !old.oauth_reorder_v1 {
            return Err(ActiveMove);
        }
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct Receipt {
    imported: usize,
    providers: Vec<String>,
}

impl Receipt {
    fn confirms(&self, req: &AuthExchangeRequest) -> bool {
        let stored: HashSet<_> = self.providers.iter().collect();
        // Legacy uploads are additive. Routed snapshots replace the full set.
        self.imported == req.credentials.len()
            && stored.len() == self.providers.len()
            && (req.routing.is_none() || stored.len() == self.imported)
            && req.credentials.keys().all(|slot| stored.contains(slot))
    }
}

pub(super) async fn publish(
    addr: &str,
    grant: &SecretString,
    req: &AuthExchangeRequest,
    guard: ImportGuard<'_>,
) -> Result<Vec<String>, ImportFailure> {
    use ImportFailure::*;
    // This is a private one-shot HTTP/1 exchange. Do not follow redirects,
    // use ambient proxies or let the transport repeat a credential write.
    let client = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(35))
        .build()
        .map_err(|_| Unavailable)?;
    check_active_logins(&client, addr, grant, req, &guard).await?;
    let response = client
        .post(format!("http://{addr}/v1/vault/import"))
        .header(GRANT_HEADER, grant.expose())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::CONNECTION, "close")
        .body(req.vault_import_payload().map_err(|_| Unavailable)?)
        .send()
        .await
        .map_err(|error| {
            if error.is_connect() {
                Unavailable
            } else {
                Unconfirmed
            }
        })?;
    if response.status() != reqwest::StatusCode::OK {
        // Old proxies report even persistence failures as 400. Never forward
        // an upstream status line, a grant or the response body to the user.
        return Err(Rejected);
    }
    // Both generations of AuthProxy frame their receipts with Content-Length.
    if !matches!(response.content_length(), Some(1..=1_048_576)) {
        return Err(Unconfirmed);
    }
    let receipt: Receipt = response.json().await.map_err(|_| Unconfirmed)?;
    if !receipt.confirms(req) {
        return Err(Unconfirmed);
    }
    Ok(receipt.providers)
}
