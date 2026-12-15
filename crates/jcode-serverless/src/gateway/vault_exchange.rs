//! One import, one authoritative acknowledgment. A dropped or malformed reply
//! may follow a committed upload. It is not permission to retry the request.
use super::{AuthExchangeRequest, GRANT_HEADER, HOSTED_NO_REPLAY, SecretString};
use std::collections::HashSet;
use std::time::Duration;

#[cfg(test)]
#[path = "vault_exchange_tests.rs"]
mod tests;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ImportFailure {
    Unavailable,
    Rejected,
    Unconfirmed,
}

impl ImportFailure {
    pub(super) fn message(&self) -> String {
        match self {
            Self::Unavailable => "auth proxy unreachable".into(),
            Self::Rejected => "vault import failed".into(),
            Self::Unconfirmed => format!(
                "{HOSTED_NO_REPLAY} account sync could not be confirmed. Check your saved logins before trying again."
            ),
        }
    }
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
