//! The account API mints a random command ID and gives it to both clients.
//! The phone sends its Git envelope here, not to the queue. The computer
//! echoes just the ID on the initial authenticated turn POST. Neither path
//! can grant access on its own, and neither must wait for the other.
use super::*;
use tokio::time::{Instant, sleep_until};
use zeroize::Zeroizing;

pub(in crate::gateway) const PATH: &str = "/v1/mobile/github/relay";
pub(in crate::gateway) const HEADER: &str = "x-jcode-mobile-command";
// Match the account API's local message delivery window.
const WINDOW: Duration = Duration::from_secs(120);
const PER_TENANT: usize = 64;
const TOTAL: usize = 4096;

pub(in crate::gateway) fn command_id(raw: &str) -> Option<Uuid> {
    let Ok(id) = Uuid::parse_str(raw) else {
        return None;
    };
    (id.get_version() == Some(uuid::Version::Random)
        && id.get_variant() == uuid::Variant::RFC4122
        && id.hyphenated().to_string() == raw)
        .then_some(id)
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct Key {
    tenant: TenantId,
    session: String,
    command: Uuid,
}

enum Side {
    Phone(Credentials),
    Native(Weak<Access>),
    Spent,
}

// Keep this separate from Relay: pending credentials contain a Relay clone.
// No cycle, durable state, per-session fallback or text/timestamp matching.
pub(in crate::gateway) struct Deliveries {
    entries: StdMutex<HashMap<Key, (Instant, Side)>>,
    verifying: Semaphore,
}

impl Default for Deliveries {
    fn default() -> Self {
        Self {
            entries: Default::default(),
            verifying: Semaphore::new(16),
        }
    }
}

impl Deliveries {
    pub(super) fn phone(
        self: &Arc<Self>,
        tenant: TenantId,
        relay: &Relay,
        body: &[u8],
    ) -> Result<(), &'static str> {
        const BAD: &str = "400 Bad Request";
        let (request, login) = relay.open(body).ok_or(BAD)?;
        let receipt: Receipt = serde_json::from_slice(request).map_err(|_| BAD)?;
        let command = command_id(receipt.command_id)
            .filter(|_| continuity::native_id(receipt.session_id))
            .ok_or(BAD)?;
        let key = Key {
            tenant,
            session: receipt.session_id.to_owned(),
            command,
        };
        self.join(key, Side::Phone(login))
    }

    pub(in crate::gateway) fn native(
        self: &Arc<Self>,
        workspace: &mut MobileWorkspace,
        command: Uuid,
    ) -> Option<Arc<Access>> {
        if workspace.is_mobile() || !workspace.git_authority().active(now_unix_s()) {
            return None;
        }
        let key = Key {
            tenant: workspace.tenant().clone(),
            session: workspace.session_id().to_owned(),
            command,
        };
        let access = Access::attach(workspace, OnceLock::new());
        if self
            .join(key, Side::Native(Arc::downgrade(&access)))
            .is_err()
        {
            return None;
        }
        Some(access)
    }

    fn join(self: &Arc<Self>, key: Key, incoming: Side) -> Result<(), &'static str> {
        const CONFLICT: &str = "409 Conflict";
        let mut entries = self.entries.lock().map_err(|_| "503 Service Unavailable")?;
        if let Some((expires, first)) = entries.get_mut(&key) {
            if Instant::now() >= *expires {
                return Err(CONFLICT);
            }
            // Only opposite sides can consume the original registration.
            let (turn, login) = match (std::mem::replace(first, Side::Spent), incoming) {
                (Side::Native(turn), Side::Phone(login))
                | (Side::Phone(login), Side::Native(turn)) => (turn, login),
                (original, _) => {
                    *first = original;
                    return Err(CONFLICT);
                }
            };
            let turn = turn
                .upgrade()
                .filter(|turn| turn.owner.git_authority().active(now_unix_s()))
                .ok_or(CONFLICT)?;
            return turn.credentials.set(Some(login)).map_err(|_| CONFLICT);
        }
        if entries.len() >= TOTAL
            || entries.keys().filter(|k| k.tenant == key.tenant).count() >= PER_TENANT
        {
            return Err("429 Too Many Requests");
        }
        let expires = Instant::now() + WINDOW;
        entries.insert(key.clone(), (expires, incoming));
        // Expire even if no more traffic arrives. The timer owns neither the
        // turn nor the login. A completed pair leaves only a short tombstone.
        let deliveries = Arc::downgrade(self);
        tokio::spawn(async move {
            sleep_until(expires).await;
            if let Some(deliveries) = deliveries.upgrade()
                && let Ok(mut entries) = deliveries.entries.lock()
            {
                entries.remove(&key);
            }
        });
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt<'a> {
    session_id: &'a str,
    command_id: &'a str,
}

pub(in crate::gateway) async fn serve(
    stream: &mut TcpStream,
    method: &str,
    capability: Option<&str>,
    body: Vec<u8>,
    account: Option<SecretString>,
    handlers: &GatewayHandlers,
    metrics: &Arc<StdMutex<GatewayMetrics>>,
) -> Result<()> {
    // The shared /mobile/github header parser already enforces a 4 KiB
    // limit, a single content length, no transfer encoding and no grants.
    let body = Zeroizing::new(body);
    if method != "POST" || capability != Some(CAP_SANDBOX_GITHUB_RELAY_V1) {
        return github_oauth::bad_request(stream).await;
    }
    let Some(verify) = handlers
        .account_verifier
        .as_ref()
        .filter(|_| handlers.turn_executor.is_some() && handlers.mobile_models.is_some())
    else {
        return github_oauth::empty(stream, "503 Service Unavailable").await;
    };
    let Some(account) = account else {
        return github_oauth::empty(stream, "401 Unauthorized").await;
    };
    let (deliveries, relay) = {
        let metrics = metrics.lock().unwrap_or_else(|e| e.into_inner());
        (metrics.github_deliveries.clone(), metrics.github.clone())
    };
    let Ok(slot) = deliveries.verifying.try_acquire() else {
        return github_oauth::empty(stream, "503 Service Unavailable").await;
    };
    let verified = verify(account.expose().to_owned()).await;
    drop(slot);
    let Ok(tenant @ TenantId::Remote(_)) = verified else {
        return github_oauth::empty(stream, "401 Unauthorized").await;
    };
    let status = deliveries
        .phone(tenant, &relay, &body)
        .err()
        .unwrap_or("202 Accepted");
    github_oauth::empty(stream, status).await
}

#[cfg(test)]
mod tests;
