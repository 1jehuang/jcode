//! A subscription can pay for the two independent connections while the user
//! types. No worker upgrade, session binding, turn ID, or prompt until send.
//! The first POST can share its own fresh capability check's TLS connection,
//! never a previous POST's (possibly draining) pool.
use super::{
    DEFAULT_SERVERLESS_URL, conversation,
    credential_lifecycle::{GrantLifecycle, sandbox},
};
use crate::tool::remote_exec::WorkerTransport;
use anyhow::Result;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;

const LIFETIME: Duration = Duration::from_secs(60);
// If most of a dial's lifetime elapsed during streaming, leave room to type
// after the terminal frame or a fresh interactive activity signal.
const MIN_REMAINING: Duration = Duration::from_secs(15);

#[cfg(test)]
#[path = "prewarm_tests.rs"]
mod tests;

pub(super) struct TurnClient {
    pub http: reqwest::Client,
    direct: bool,
}

impl TurnClient {
    pub fn new(gateway: &str) -> Result<Self> {
        // The account bearer requires no_proxy(). Don't impose that on normal
        // health/turn traffic when reqwest could select a proxy, including
        // Windows and macOS settings not visible in the environment. Reqwest
        // reads the real process environment, not our in-process overlay.
        #[allow(clippy::disallowed_methods)]
        let direct = gateway == DEFAULT_SERVERLESS_URL
            && !cfg!(any(windows, target_os = "macos"))
            && !["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]
                .iter()
                .any(|key| jcode_env::var_os(key).is_some() || std::env::var_os(key).is_some());
        let http = if direct {
            sandbox::direct_client()?
        } else {
            super::build_client(gateway, None)?
        };
        Ok(Self { http, direct })
    }

    pub fn for_account(&self) -> Option<reqwest::Client> {
        self.direct.then(|| self.http.clone())
    }
}

#[derive(Default)]
pub(super) struct Connections {
    pub worker: Option<WorkerTransport>,
    pub turn: Option<TurnClient>,
    pub http_ready: bool,
    pub priming: Option<AbortOnDropHandle<()>>,
    pub request_routed: bool,
}

struct Attempt {
    gateway: String,
    expires: Instant,
    ready: Arc<Mutex<Connections>>,
    task: AbortOnDropHandle<()>,
}

#[derive(Default)]
struct State {
    subscribed: bool,
    attempt: Option<Attempt>,
}

#[derive(Default)]
pub(super) struct Warmup(Mutex<State>);

impl Warmup {
    /// The hosted edge routes at request time. A custom TCP load balancer
    /// could bind a silent socket to a draining generation at dial time.
    fn request_routed(gateway: &str) -> bool {
        gateway == DEFAULT_SERVERLESS_URL
            || ((cfg!(test) || jcode_env::var("JCODE_TEST_SESSION").as_deref() == Ok("1"))
                && gateway.strip_prefix("http://").is_some_and(|addr| {
                    addr.parse::<std::net::SocketAddr>()
                        .is_ok_and(|s| s.ip().is_loopback())
                }))
    }

    pub fn subscribe(&self, gateway: &str, grants: Option<&GrantLifecycle>, provider: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).subscribed = true;
        self.replenish(gateway, grants, provider);
    }

    pub fn replenish(&self, gateway: &str, grants: Option<&GrantLifecycle>, provider: &str) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !state.subscribed
            || !Self::request_routed(gateway)
            || state
                .attempt
                .as_ref()
                .is_some_and(|a| a.gateway == gateway && a.expires > Instant::now() + MIN_REMAINING)
        {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let ready = Arc::new(Mutex::new(Connections {
            request_routed: true,
            ..Default::default()
        }));
        let slot = ready.clone();
        let endpoint = gateway.to_owned();
        let provider = provider.to_owned();
        let grants = grants.cloned();
        let expires = Instant::now() + LIFETIME;
        let task = runtime.spawn(async move {
            let dial = async {
                if let Ok(socket) = WorkerTransport::connect(&endpoint).await {
                    slot.lock().unwrap_or_else(|e| e.into_inner()).worker = Some(socket);
                }
            };
            let prime = async {
                let Ok(client) = TurnClient::new(&endpoint) else {
                    return;
                };
                // Publish the pool, not the result. A foreground GET can use
                // a multiplexed connection or race its own dial against this
                // connection returning to the idle pool.
                let http = client.http.clone();
                slot.lock().unwrap_or_else(|e| e.into_inner()).turn = Some(client);
                let result =
                    conversation::check_gateway(&http, &endpoint, None, provider == "worker").await;
                let support = {
                    let mut ready = slot.lock().unwrap_or_else(|e| e.into_inner());
                    // A late speculative response must not start discovery
                    // after the foreground has consumed this slot.
                    if ready.turn.is_none() {
                        return;
                    }
                    let Ok(support) = result else {
                        ready.turn = None;
                        return;
                    };
                    ready.http_ready = true;
                    support
                };
                // This hint only permits the existing read-only enrollment
                // query. Recheck capabilities AND the current login on send.
                if support.sandbox
                    && let Some(grants) = grants
                {
                    grants.prime_enrollment(&endpoint, &provider).await;
                }
            };
            let probes = async { tokio::join!(dial, prime) };
            if tokio::time::timeout(Duration::from_secs(10), probes)
                .await
                .is_err()
            {
                // Keep any completed connection until expiry. The foreground
                // still verifies capabilities and supplies missing transports.
                crate::logging::debug("Hosted connection prewarm timed out");
            }
            // A handoff emptied this slot. Nothing left to expire.
            if !slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .request_routed
            {
                return;
            }
            tokio::time::sleep_until(expires).await;
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Connections::default();
        });
        state.attempt = Some(Attempt {
            gateway: gateway.into(),
            expires,
            ready,
            task: AbortOnDropHandle::new(task),
        });
    }

    /// Never join a speculative dial. Transfer only the HTTP pool and any
    /// completed worker socket, never a speculative admission decision.
    pub fn take(&self, gateway: &str) -> Connections {
        let Some(attempt) = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .attempt
            .take()
        else {
            return Connections::default();
        };
        if attempt.gateway != gateway || Instant::now() >= attempt.expires {
            return Connections::default();
        }
        let mut taken =
            std::mem::take(&mut *attempt.ready.lock().unwrap_or_else(|e| e.into_inner()));
        if taken.turn.is_some() && !taken.http_ready {
            taken.priming = Some(attempt.task);
        }
        taken
    }
}
