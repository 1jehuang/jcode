//! Optional, read-only discovery for a native turn. No provisioning or grant
//! exchange here. Errors mean ordinary chat, never a retry of a submitted turn.
use super::{GrantLifecycle, expiry};
use crate::serverless_client::{DEFAULT_SERVERLESS_URL, mobile_relay, now_unix_s};
use crate::subscription_catalog as catalog;
use jcode_serverless::gateway::{TurnRequest, valid_session_id};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

const DISCOVERY: &str = "https://api.jcode.sh/v1/cloud/execution";
const DEADLINE: Duration = Duration::from_millis(1200);
const MAX_RESPONSE: usize = 16 * 1024;
const TTL: Duration = Duration::from_secs(30);
const ERROR_COOLDOWN: Duration = Duration::from_secs(5);

// The per-lifecycle cache holds only this immutable decision, never a key,
// request, response, or error. The key digest also fences same-account rotation.
#[derive(Clone, Copy)]
pub(in crate::serverless_client) struct Enrollment {
    identity: [u8; 32],
    enabled: bool,
    expires: Instant,
}

struct Login {
    identity: [u8; 32],
    bearer: HeaderValue,
}

fn active_login(tenant: &str) -> Option<Login> {
    login(
        tenant,
        mobile_relay::read_only()
            || mobile_relay::execution()
            || jcode_env::var_os("JCODE_EXECUTION_ACCOUNT_SHA256").is_some(),
        catalog::configured_api_base,
        || {
            crate::provider_catalog::load_env_value_from_env_or_config(
                catalog::JCODE_ACCOUNT_ID_ENV,
                catalog::JCODE_ENV_FILE,
            )
        },
        catalog::configured_api_key,
    )
}

fn login(
    tenant: &str,
    restricted: bool,
    api_base: impl FnOnce() -> Option<String>,
    account: impl FnOnce() -> Option<String>,
    token: impl FnOnce() -> Option<String>,
) -> Option<Login> {
    if restricted
        || api_base().is_some_and(|base| base != catalog::DEFAULT_JCODE_API_BASE)
        || account()? != tenant
    {
        return None;
    }
    let token = token()?;
    if token.is_empty() || token.len() > 4096 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let identity = Sha256::new()
        .chain_update(tenant)
        .chain_update([0])
        .chain_update(&token)
        .finalize()
        .into();
    let Ok(mut bearer) = HeaderValue::from_str(&format!("Bearer {token}")) else {
        return None;
    };
    bearer.set_sensitive(true);
    Some(Login { identity, bearer })
}

impl GrantLifecycle {
    /// Called only after an anonymous probe advertised sandbox support. A
    /// subscription must not sign in, renew a grant, or provision a sandbox.
    pub(in crate::serverless_client) async fn prime_enrollment(
        &self,
        gateway: &str,
        provider: &str,
    ) {
        if gateway != DEFAULT_SERVERLESS_URL
            || self.gateway_url != gateway
            || !matches!(provider, "openai" | "anthropic")
            || jcode_serverless::TenantId::remote(&self.tenant_id).is_err()
        {
            return;
        }
        let current = self.current(provider);
        if !current
            .try_lock()
            .is_ok_and(|grant| grant.expires_at > now_unix_s())
        {
            return;
        }
        self.enrollment_with(active_login, discover).await;
    }

    // This is a local scope check. Only the runtime verifies grant signatures
    // and the actual account behind the bearer.
    fn eligible(&self, gateway: &str, session: &str, grant: &str, request: &TurnRequest) -> bool {
        gateway == DEFAULT_SERVERLESS_URL
            && self.gateway_url == gateway
            && valid_session_id(session)
            && matches!(request.provider.as_str(), "openai" | "anthropic")
            && request.context.as_ref().is_some_and(|context| {
                context.inference_binding.is_none()
                    && !context.worker_owns_loop
                    && !context.worker_handles_tools
            })
            && jcode_serverless::TenantId::remote(&self.tenant_id).is_ok()
            && grant.rsplit_once('.').is_some_and(|(_, sig)| {
                sig.len() == 64 && sig.bytes().all(|b| b.is_ascii_hexdigit())
            })
            && expiry(grant, &self.tenant_id, &request.provider)
                .is_some_and(|exp| exp > now_unix_s())
    }

    pub(in crate::serverless_client) async fn sandbox_enrollment(
        &self,
        gateway: &str,
        session: &str,
        grant: &str,
        request: &TurnRequest,
    ) -> Option<Enrollment> {
        if !self.eligible(gateway, session, grant, request) {
            return None;
        }
        self.enrollment_with(active_login, discover).await
    }

    async fn enrollment_with<F: Future<Output = Option<bool>>>(
        &self,
        load: impl FnOnce(&str) -> Option<Login>,
        probe: impl FnOnce(HeaderValue) -> F,
    ) -> Option<Enrollment> {
        // Coalesce concurrent forks without blocking grant renewal. Load the
        // account after waiting so a queued turn cannot probe a stale login.
        let deadline = Instant::now() + DEADLINE;
        let Ok(mut cache) = timeout_at(deadline, self.enrollment.lock()).await else {
            // Another discovery owns the cache. Don't delay ordinary chat or
            // attempt a second probe after this turn's deadline.
            return None;
        };
        let Login { identity, bearer } = load(&self.tenant_id)?;
        if let Some(entry) = *cache
            && entry.fresh_for(identity)
        {
            return entry.enabled.then_some(entry);
        }
        let (enabled, lifetime) = match timeout_at(deadline, probe(bearer)).await {
            Ok(Some(enabled)) => (enabled, TTL),
            // An unavailable probe is not an authoritative opt-out.
            Ok(None) | Err(_) => (false, ERROR_COOLDOWN),
        };
        let entry = Enrollment {
            identity,
            enabled,
            expires: Instant::now() + lifetime,
        };
        *cache = Some(entry);
        entry.enabled.then_some(entry)
    }
}

impl Enrollment {
    pub(in crate::serverless_client) fn same_login(&self, original: Self) -> bool {
        original.enabled && self.enabled && self.fresh_for(original.identity)
    }

    fn fresh_for(&self, identity: [u8; 32]) -> bool {
        self.identity == identity && Instant::now() < self.expires
    }

    // The account can change while discovery, worker attachment or turn
    // registration is in flight. Read it again immediately before the POST.
    pub(in crate::serverless_client) fn authorization(
        self,
        lifecycle: &GrantLifecycle,
    ) -> Option<HeaderValue> {
        self.authorize(active_login(&lifecycle.tenant_id)?)
    }

    fn authorize(self, login: Login) -> Option<HeaderValue> {
        (self.enabled && self.fresh_for(login.identity)).then_some(login.bearer)
    }
}

pub(in crate::serverless_client) fn direct_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(30))
        .build()
}

fn discovery_request(client: &reqwest::Client, bearer: HeaderValue) -> reqwest::RequestBuilder {
    client
        .get(DISCOVERY)
        .timeout(DEADLINE)
        .header(AUTHORIZATION, bearer)
}

async fn discover(bearer: HeaderValue) -> Option<bool> {
    // Never fall back to a less restrictive transport or log account data.
    let Ok(client) = direct_client() else {
        return None;
    };
    let Ok(response) = discovery_request(&client, bearer).send().await else {
        return None;
    };
    read_enrollment(response).await
}

async fn read_enrollment(mut response: reqwest::Response) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct Status {
        enabled: bool,
    }
    if response.status() != reqwest::StatusCode::OK
        || response
            .content_length()
            .is_some_and(|n| n > MAX_RESPONSE as u64)
    {
        return None;
    }
    let mut body = Vec::new();
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            // Even a syntactically valid prefix is not a complete decision.
            Err(_) => return None,
        };
        if chunk.len() > MAX_RESPONSE - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    // serde also accepts a struct encoded as a sequence. Require the object.
    if !body.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    match serde_json::from_slice::<Status>(&body) {
        Ok(status) => Some(status.enabled),
        Err(_) => None,
    }
}

#[cfg(test)]
#[path = "sandbox_tests.rs"]
mod tests;
