//! Authenticated multi-tenant HTTP gateway for Serverless Jcode.
//!
//! Verifies `X-Jcode-Tenant-Grant` on every request, constructs a scoped
//! [`TenantContext`] + [`TenantStore`], and serves strictly tenant-isolated
//! session state (`/v1/sessions/<id>`) plus `/health`.

use crate::auth_proxy::{GRANT_HEADER, TenantGrantSigner};
use crate::{SecretString, TenantContext, TenantId};
use anyhow::Result;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

mod cancellation;
mod client_identity;
mod disk;
pub mod handoff;
mod hardware;
pub use hardware::TenantHardwareSnapshot;
mod idle;
mod inventory;
mod metrics;
mod onboarding;
pub mod oplog;
pub use onboarding::{OnboardingEvent, TenantOnboardingSnapshot};
pub mod session_index;
mod session_usage;
mod turn_log;
pub use session_usage::{SessionErrorSnapshot, SessionUsageSnapshot, TurnUsage};
pub use turn_log::TurnLogEntry;
mod turn_stream;
mod turns;
mod usage;
pub use cancellation::{
    InterleaveRequest, LiveTurnEvent, LiveTurnProgress, live_event_reporter, live_interleave_taker,
    live_text_reporter, live_usage_reporter, report_live_usage,
};
pub use disk::DiskProfile;
pub use metrics::{
    ClosedSessionSnapshot, ConnectedClientSnapshot, GatewayStatusSnapshot, HostResources,
    MemoryProfile, ReloadHandler, ReloadRequest, TurnCheckpoint, TurnSnapshot, VaultTenantSummary,
    WorkerSnapshot,
};
use metrics::{GatewayMetrics, now_unix_s};
use turns::handle_live_turn;
pub use usage::meter as meter_worker;
pub use usage::{TenantEntitlementSnapshot, set_verified_account, set_verified_allowance};

pub const WORKER_UPGRADE_PROTOCOL: &str = "jcode-exec-worker";
/// Lifetime of gateway-minted Auth Proxy grants used while executing a turn.
/// Long agentic turns must not outlive their credential lookups.
const INTERNAL_TURN_GRANT_TTL_SECS: u64 = 24 * 3600;
pub const WORKDIR_HEADER: &str = "x-jcode-workdir";
/// Name of the execution environment a worker provides (e.g. laptop hostname).
pub const ENV_NAME_HEADER: &str = "x-jcode-env";
pub const ADMIN_TOKEN_HEADER: &str = "x-jcode-admin-token";
// A tool image can be 20 MiB before base64 encoding. Allow that image plus
// structured conversation history, while keeping every request strictly bounded.
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_HEADER_LINES: usize = 64;
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_TURNS_PER_MINUTE: usize = 60;

/// Resolves `<tenant>/<session>` to a saved gateway session file, rejecting traversal.
fn admin_session_path(storage_root: &std::path::Path, rest: &str) -> Option<std::path::PathBuf> {
    let (tenant, session) = rest.split_once('/')?;
    let ok = |v: &str| {
        !v.is_empty()
            && v.len() <= 128
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    (ok(tenant) && ok(session)).then(|| {
        storage_root
            .join("tenants")
            .join(tenant)
            .join("sessions")
            .join(format!("{session}.json"))
    })
}

/// Saved transcripts are only written when a turn completes. Merge the turn
/// checkpoint so sessions whose first (or latest) turn is still running, or
/// died mid-turn, still show their conversation including the pending prompt.
fn admin_transcript_view(
    transcript: Option<Vec<u8>>,
    checkpoint: Option<Vec<u8>>,
    progress: Option<LiveTurnProgress>,
) -> Option<Vec<u8>> {
    let checkpoint: Option<serde_json::Value> =
        checkpoint.and_then(|b| serde_json::from_slice(&b).ok());
    let pending = checkpoint
        .as_ref()
        .filter(|c| c["in_flight"].as_bool().unwrap_or(false) || transcript.is_none());
    let Some(cp) = pending else {
        return transcript;
    };
    let mut saved: serde_json::Value = match &transcript {
        Some(bytes) => serde_json::from_slice(bytes).ok()?,
        None => serde_json::json!({ "turns": [] }),
    };
    let prompt = cp["prompt"].as_str().unwrap_or_default();
    let mut history = cp["context"]["history"]
        .as_array()
        .cloned()
        .or_else(|| {
            saved["context"]["history"]
                .as_array()
                .filter(|h| !h.is_empty())
                .cloned()
        })
        .or_else(|| saved["relay_history"].as_array().cloned())
        .unwrap_or_default();
    match &cp["context"]["current_message"] {
        serde_json::Value::Null if !prompt.is_empty() => history.push(serde_json::json!({
            "role": "user",
            "content": [{"type": "text", "text": prompt}],
        })),
        serde_json::Value::Null => {}
        message => history.push(message.clone()),
    }
    if history.is_empty() {
        return transcript;
    }
    // The viewer prefers `context.history`; drop the stale one so the merged
    // relay history (which includes the pending turn) is shown.
    if let Some(obj) = saved.as_object_mut() {
        obj.remove("context");
        obj.insert("relay_history".into(), serde_json::Value::Array(history));
        obj.insert("in_flight".into(), cp["in_flight"].clone());
        // An abandoned checkpoint still has a prompt, but no running agent.
        obj.insert("live_progress".into(), serde_json::json!(progress));
        obj.insert("turn_started_at".into(), cp["updated_at_unix_s"].clone());
    }
    serde_json::to_vec(&saved).ok()
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
pub const CAPABILITIES_HEADER: &str = "x-jcode-capabilities";
/// Untrusted display metadata, never used to authorize or route a turn.
pub const CLIENT_VERSION_HEADER: &str = "x-jcode-client-version";
/// Optional worker handshake identity for locality telemetry, not authentication.
pub const CLIENT_ENV_HEADER: &str = "x-jcode-client-env";
fn client_env(value: &str) -> Option<String> {
    (value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        }))
    .then(|| value.to_ascii_lowercase())
}
const CLIENT_OS_HEADER: &str = "x-jcode-client-os";
fn client_os(value: &str) -> Option<&'static str> {
    const SYSTEMS: &[&str] = &[
        "linux",
        "macos",
        "windows",
        "android",
        "ios",
        "freebsd",
        "openbsd",
        "netbsd",
        "dragonfly",
        "illumos",
        "solaris",
        "aix",
        "haiku",
        "hurd",
        "redox",
        "fuchsia",
        "visionos",
        "tvos",
        "watchos",
    ];
    if value.len() > 16 {
        return None;
    }
    SYSTEMS
        .iter()
        .copied()
        .find(|os| value.eq_ignore_ascii_case(os))
}
fn client_version(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+')))
    .then_some(value)
}
pub const TURN_ID_HEADER: &str = "x-jcode-turn-id";
/// Set by a client that has no turn of its own in flight for the session, so
/// any turn the gateway still runs for it is orphaned (e.g. the client's local
/// server reloaded mid-turn) and may be cancelled in favor of this one.
pub const SUPERSEDE_STALE_TURN_HEADER: &str = "x-jcode-supersede-stale-turn";
/// Client opt-in for a `text/event-stream` turn response: live text and token
/// events, then one terminal `done` or `error` event. Older gateways ignore it
/// and reply with plain JSON, which clients detect by content type.
pub const STREAM_TURN_HEADER: &str = "x-jcode-stream-turn";

pub const CAP_TURNS_V1: &str = "turns.v1";
pub const CAP_WORKER_INFERENCE_V1: &str = "worker_inference.v1";
pub const CAP_ACCOUNT_ROUTING_V1: &str = "account_routing.v1";
/// Exact model and saved-account pins are honored rather than silently dropped.
pub const CAP_EXACT_ROUTE_V1: &str = "exact_route.v1";
pub const CAP_TURN_CONTEXT_V1: &str = "turn_context.v1";
pub const CAP_TURN_CONTROLS_V1: &str = "turn_controls.v1";
pub const CAP_TURN_CANCEL_V1: &str = "turns.cancel.v1";
pub const CAP_IDLE_CLOSE_V1: &str = "worker.idle_close.v1";
pub const CAP_EXEC_WORKER_V1: &str = "exec_worker.v1";
pub const CAP_OUTPUT_CHUNK_V1: &str = "output_chunk.v1";
pub const CAP_PROBE_ENV_V1: &str = "probe_env.v1";
pub const CAP_RUN_HOOK_V1: &str = "run_hook.v1";
pub const CAP_TURN_PROGRESS_V1: &str = "turns.progress.v1";
pub const CAP_TURN_STREAM_V1: &str = "turns.stream.v1";

pub const SERVER_SUPPORTED_CAPABILITIES: &[&str] = &[
    CAP_TURNS_V1,
    "handoff.v1",
    CAP_TURN_CONTEXT_V1,
    CAP_TURN_CONTROLS_V1,
    CAP_ACCOUNT_ROUTING_V1,
    CAP_WORKER_INFERENCE_V1,
    CAP_EXACT_ROUTE_V1,
    CAP_TURN_CANCEL_V1,
    CAP_EXEC_WORKER_V1,
    CAP_OUTPUT_CHUNK_V1,
    CAP_PROBE_ENV_V1,
    CAP_RUN_HOOK_V1,
    CAP_TURN_PROGRESS_V1,
    CAP_TURN_STREAM_V1,
];

/// Verify that a client advertising `X-Jcode-Capabilities` supports all
/// `required` capabilities. Clients that do not send the header are treated as
/// unspecified (legacy/curl) so basic tooling keeps working.
pub fn check_capabilities(
    header: Option<&str>,
    required: &[&str],
) -> std::result::Result<(), Vec<String>> {
    let Some(raw) = header else {
        return Ok(());
    };
    let offered: HashSet<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let missing: Vec<String> = required
        .iter()
        .filter(|req| !offered.contains(**req))
        .map(|s| (*s).to_string())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct TurnRoute {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_method: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TurnContext {
    /// Ephemeral handle on the submitting worker, never a vault credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inference_binding: Option<String>,
    /// Agent-native providers expect user messages, not a second tool loop.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worker_owns_loop: bool,
    /// Session-local worker affinity and telemetry. Never an authorization token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitting_client_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<TurnRoute>,
    /// A default source account may use its existing consented same-provider
    /// pool. Explicit/manual routes and old clients remain exact by default.
    #[serde(default)]
    pub allow_account_failover: bool,
    /// Per-session requested effort, applied by the native tenant provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Native application Message values. An explicit empty list starts fresh.
    #[serde(default)]
    pub history: Vec<serde_json::Value>,
    /// A per-conversation override, never a process-global environment change.
    #[serde(default)]
    pub system: Option<String>,
    /// Native current Message, including images and provider/tool content.
    /// Kept separate from history so the current turn is appended exactly once.
    #[serde(default)]
    pub current_message: Option<serde_json::Value>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TurnRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_title: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<TurnContext>,
    #[serde(default = "default_provider")]
    pub provider: String,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TurnResult {
    /// Provider measurements supplied by the trusted turn executor only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TurnUsage>,
    pub response: String,
    /// Complete post-turn native history, committed with the transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<TurnContext>,
    /// Stable vault account key (e.g. `claude:work`, `anthropic-api`) that
    /// actually served this turn after any automatic failover. Display only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_account: Option<String>,
}

pub type TurnExecutor = Arc<
    dyn Fn(
            TenantContext,
            String,
            TurnRequest,
        ) -> Pin<Box<dyn Future<Output = Result<TurnResult>> + Send>>
        + Send
        + Sync,
>;

pub type WorkerAttachHandler = Arc<
    dyn Fn(
            TenantContext,
            String,
            TcpStream,
            Option<String>,
            Option<String>,
            Option<String>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

pub type AccountVerifier =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<TenantId>> + Send>> + Send + Sync>;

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
pub fn validate_byok_snapshot(credentials: &HashMap<String, String>) -> Result<()> {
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
    fn vault_import_payload(&self) -> Result<String> {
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

#[derive(Clone, Default)]
pub struct GatewayHandlers {
    pub turn_executor: Option<TurnExecutor>,
    pub worker_attach: Option<WorkerAttachHandler>,
    /// Verifies a Jcode account token and returns the canonical `TenantId` for `POST /v1/auth/exchange`.
    pub account_verifier: Option<AccountVerifier>,
    /// Triggered by authenticated `POST /v1/admin/reload` (e.g. from a GitHub Release webhook).
    pub reload_handler: Option<ReloadHandler>,
    /// When set, `GET /v1/admin/status` and `POST /v1/admin/reload` require `X-Jcode-Admin-Token` matching this secret.
    pub admin_token: Option<SecretString>,
    /// Optional override for per-tenant turns/minute rate limit (defaults to 60).
    pub max_turns_per_minute: Option<usize>,
}

/// Scan `storage_root` for any `sessions/*.checkpoint.json` files left `in_flight`
/// from an interrupted reload or crash.
#[cfg(unix)]
pub fn scan_inflight_checkpoints(storage_root: &std::path::Path) -> Vec<TurnCheckpoint> {
    inventory::stored_sessions(storage_root)
        .into_iter()
        .filter_map(|(tenant, id)| {
            let bytes = inventory::checkpoint_bytes(storage_root, &tenant, &id)?;
            let cp: TurnCheckpoint = serde_json::from_slice(&bytes).ok()?;
            (cp.tenant_id == tenant && cp.session_id == id && cp.in_flight).then_some(cp)
        })
        .collect()
}

#[cfg(not(unix))]
pub fn scan_inflight_checkpoints(storage_root: &std::path::Path) -> Vec<TurnCheckpoint> {
    let mut found = Vec::new();
    let tenants_dir = storage_root.join("tenants");
    let Ok(tenants) = std::fs::read_dir(&tenants_dir) else {
        return found;
    };
    for entry in tenants.flatten() {
        let sessions_dir = entry.path().join("sessions");
        let Ok(files) = std::fs::read_dir(&sessions_dir) else {
            continue;
        };
        for file in files.flatten() {
            let name = file.file_name();
            if !name.to_string_lossy().ends_with(".checkpoint.json") {
                continue;
            }
            if let Ok(raw) = std::fs::read(file.path())
                && let Ok(cp) = serde_json::from_slice::<TurnCheckpoint>(&raw)
                && cp.in_flight
            {
                found.push(cp);
            }
        }
    }
    found
}

fn operator_setting(name: &str) -> Result<Option<String>> {
    match jcode_env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => anyhow::bail!("{name} must be Unicode"),
    }
}

fn recovery_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off"
        )
    })
}

#[test]
fn rolling_recovery_requires_explicit_operator_opt_out() {
    for value in [None, Some(""), Some("1"), Some("true"), Some("typo")] {
        assert!(recovery_enabled(value));
    }
    for value in [Some("0"), Some("false"), Some(" off "), Some("FALSE")] {
        assert!(!recovery_enabled(value));
    }
}

pub struct ServerlessGateway {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl ServerlessGateway {
    pub async fn start(
        bind_addr: SocketAddr,
        storage_root: PathBuf,
        proxy_endpoint: String,
        signer: TenantGrantSigner,
    ) -> Result<Self> {
        Self::start_with_handlers(
            bind_addr,
            storage_root,
            proxy_endpoint,
            signer,
            GatewayHandlers::default(),
        )
        .await
    }

    pub async fn start_with_handlers(
        bind_addr: SocketAddr,
        storage_root: PathBuf,
        proxy_endpoint: String,
        signer: TenantGrantSigner,
        mut handlers: GatewayHandlers,
    ) -> Result<Self> {
        let listener = TcpListener::bind(bind_addr).await?;
        let addr = listener.local_addr()?;
        // A rolling replacement can share tenant storage while the previous
        // generation still owns live turns. Recovery must then be explicitly
        // disabled to avoid replaying those turns and their tool side effects.
        // Only the operator's process environment controls this startup policy.
        let recover = operator_setting("JCODE_SERVERLESS_RECOVER_INFLIGHT")?;
        let recovered = if recovery_enabled(recover.as_deref()) {
            scan_inflight_checkpoints(&storage_root)
        } else {
            Vec::new()
        };
        let mut initial_metrics = GatewayMetrics::new(proxy_endpoint.clone(), storage_root.clone());
        let idle = idle::Policy::parse(operator_setting("JCODE_SERVERLESS_IDLE_CLOSE_SECS")?)?;
        if !cfg!(test) {
            initial_metrics.session_usage.start_release_refresh();
        }
        handlers.turn_executor = handlers
            .turn_executor
            .take()
            .map(|executor| initial_metrics.hardware.wrap(executor));
        initial_metrics.idle = idle.clone();
        initial_metrics.resumed_on_boot = recovered.len();
        let metrics = Arc::new(StdMutex::new(initial_metrics));

        // Like local Jcode reload, automatically resume any in-flight turns left
        // behind by the previous binary generation.
        if !recovered.is_empty()
            && let Some(executor) = handlers.turn_executor.clone()
        {
            let storage_root_bg = storage_root.clone();
            let proxy_endpoint_bg = proxy_endpoint.clone();
            let signer_bg = signer.clone();
            let recovery_metrics = metrics.clone();
            tokio::spawn(async move {
                for cp in recovered {
                    let tid = match TenantId::remote(&cp.tenant_id) {
                        Ok(tid) => tid,
                        Err(error) => {
                            crate::gateway::oplog::log(format!(
                                "gateway checkpoint tenant invalid: {error:#}"
                            ));
                            continue;
                        }
                    };
                    let grant = signer_bg.issue(&tid, &cp.provider, INTERNAL_TURN_GRANT_TTL_SECS);
                    let ctx = match TenantContext::remote(
                        tid,
                        &storage_root_bg,
                        proxy_endpoint_bg.clone(),
                        grant,
                    ) {
                        Ok(ctx) => ctx,
                        Err(error) => {
                            crate::gateway::oplog::log(format!(
                                "gateway checkpoint store unavailable: {error:#}"
                            ));
                            continue;
                        }
                    };
                    let _turn = idle.track(ctx.tenant_id.as_key(), &cp.session_id, true);
                    match turns::resume_checkpoint(ctx, cp, &executor).await {
                        Ok(turn) => recovery_metrics
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .session_usage
                            .record(turn),
                        Err(error) => crate::gateway::oplog::log(format!(
                            "gateway checkpoint recovery failed: {error:#}"
                        )),
                    }
                }
            });
        }
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let storage_root = storage_root.clone();
                let proxy_endpoint = proxy_endpoint.clone();
                let signer = signer.clone();
                let handlers = handlers.clone();
                let metrics = Arc::clone(&metrics);
                tokio::spawn(async move {
                    if let Err(error) = handle_request(
                        stream,
                        storage_root,
                        proxy_endpoint,
                        signer,
                        handlers,
                        metrics,
                    )
                    .await
                    {
                        crate::gateway::oplog::log(format!("gateway request failed: {error:#}"));
                    }
                });
            }
        });
        Ok(Self { addr, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for ServerlessGateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn respond(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    Ok(())
}

/// Session identifiers accepted by the gateway and safe as local store keys.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn handle_request(
    mut stream: TcpStream,
    storage_root: PathBuf,
    proxy_endpoint: String,
    signer: TenantGrantSigner,
    handlers: GatewayHandlers,
    metrics: Arc<StdMutex<GatewayMetrics>>,
) -> Result<()> {
    let mut reader = BufReader::new(&mut stream);
    let mut request_line = String::new();
    let Ok(Ok(n)) =
        tokio::time::timeout(REQUEST_READ_TIMEOUT, reader.read_line(&mut request_line)).await
    else {
        return Ok(());
    };
    if n == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");

    let mut grant_token: Option<String> = None;
    let mut admin_token_hdr: Option<String> = None;
    let mut upgrade_proto: Option<String> = None;
    let mut workdir_header: Option<String> = None;
    let mut env_name_header: Option<String> = None;
    let mut capabilities_header: Option<String> = None;
    let mut version_header = None;
    let mut os_header = None;
    let mut client_env_header = None;
    let mut saw_client_env = false;
    let mut saw_client_os = false;
    let mut saw_client_version = false;
    let mut turn_id_header: Option<String> = None;
    let mut supersede_stale_turn = false;
    let mut stream_turn = false;
    let mut migration = handoff::Headers::default();
    let mut content_length: usize = 0;
    let mut header_count: usize = 0;
    loop {
        let mut line = String::new();
        let Ok(Ok(n)) =
            tokio::time::timeout(REQUEST_READ_TIMEOUT, reader.read_line(&mut line)).await
        else {
            drop(reader);
            return respond(
                &mut stream,
                "408 Request Timeout",
                "text/plain",
                b"request timeout",
            )
            .await;
        };
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        header_count += 1;
        if header_count > MAX_HEADER_LINES {
            drop(reader);
            return respond(
                &mut stream,
                "431 Request Header Fields Too Large",
                "text/plain",
                b"too many headers",
            )
            .await;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == GRANT_HEADER {
                grant_token = Some(val.to_string());
            } else if key == ADMIN_TOKEN_HEADER {
                admin_token_hdr = Some(val.to_string());
            } else if key == "upgrade" {
                upgrade_proto = Some(val.to_string());
            } else if key == ENV_NAME_HEADER {
                env_name_header = Some(val.to_string());
            } else if key == WORKDIR_HEADER {
                workdir_header = Some(val.to_string());
            } else if key == CAPABILITIES_HEADER {
                capabilities_header = Some(val.to_string());
            } else if matches!(
                key.as_str(),
                CLIENT_VERSION_HEADER | CLIENT_OS_HEADER | CLIENT_ENV_HEADER
            ) {
                let line_value = v
                    .strip_suffix("\r\n")
                    .or_else(|| v.strip_suffix('\n'))
                    .unwrap_or(v);
                let value = line_value.trim_matches([' ', '\t']);
                if key == CLIENT_ENV_HEADER {
                    client_env_header = if saw_client_env {
                        None
                    } else {
                        client_env(value)
                    };
                    saw_client_env = true;
                } else if key == CLIENT_OS_HEADER {
                    os_header = if saw_client_os {
                        None
                    } else {
                        client_os(value)
                    };
                    saw_client_os = true;
                } else {
                    version_header = if saw_client_version {
                        None
                    } else {
                        client_version(value).map(str::to_owned)
                    };
                    saw_client_version = true;
                }
            } else if key == "x-jcode-handoff" {
                migration.enabled = val == "v1";
            } else if key == "x-jcode-resume" {
                migration.resume = Some(val.to_owned());
            } else if key == TURN_ID_HEADER {
                turn_id_header = Some(val.to_string());
            } else if key == SUPERSEDE_STALE_TURN_HEADER {
                supersede_stale_turn = val == "1";
            } else if key == STREAM_TURN_HEADER {
                stream_turn = val == "1";
            } else if key == "content-length" {
                content_length = val.parse().unwrap_or(0);
            }
        }
    }
    if content_length > MAX_BODY_BYTES {
        drop(reader);
        return respond(
            &mut stream,
            "413 Payload Too Large",
            "text/plain",
            b"payload exceeds 32 MiB limit",
        )
        .await;
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let Ok(Ok(_)) =
            tokio::time::timeout(REQUEST_READ_TIMEOUT, reader.read_exact(&mut body)).await
        else {
            drop(reader);
            return respond(
                &mut stream,
                "408 Request Timeout",
                "text/plain",
                b"body read timeout",
            )
            .await;
        };
    }
    drop(reader);

    if method == "GET" && path == "/health" {
        let body = serde_json::json!({
            "ok": true,
            "capabilities": SERVER_SUPPORTED_CAPABILITIES,
        })
        .to_string();
        return respond(&mut stream, "200 OK", "application/json", body.as_bytes()).await;
    }

    // Operator resume menu: summaries of every saved transcript. Admin token required.
    if method == "GET" && path == "/v1/admin/sessions" {
        let authorized = handlers.admin_token.as_ref().is_some_and(|expected| {
            !expected.expose().is_empty()
                && admin_token_hdr
                    .as_ref()
                    .is_some_and(|p| ct_eq(p.as_bytes(), expected.expose().as_bytes()))
        });
        if !authorized {
            return respond(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"admin token required",
            )
            .await;
        }
        let root = storage_root.clone();
        let list = tokio::task::spawn_blocking(move || session_index::saved_sessions(&root))
            .await
            .unwrap_or_default();
        let json = serde_json::to_vec(&list)?;
        return respond(&mut stream, "200 OK", "application/json", &json).await;
    }

    // Operator transcript viewer. Unlike status, this always requires a configured token.
    if method == "GET"
        && let Some(rest) = path.strip_prefix("/v1/admin/session/")
    {
        let authorized = handlers.admin_token.as_ref().is_some_and(|expected| {
            !expected.expose().is_empty()
                && admin_token_hdr
                    .as_ref()
                    .is_some_and(|p| ct_eq(p.as_bytes(), expected.expose().as_bytes()))
        });
        if !authorized {
            return respond(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"admin token required",
            )
            .await;
        }
        let Some(file) = admin_session_path(&storage_root, rest) else {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"bad session path",
            )
            .await;
        };
        // Sample activity before disk. If the turn finishes during these reads,
        // either the cleared checkpoint wins or the viewer will poll again.
        let registry = Arc::clone(
            &metrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancellations,
        );
        let progress = rest
            .split_once('/')
            .and_then(|(tenant, session)| registry.admin_progress(tenant, session));
        let checkpoint = tokio::fs::read(file.with_extension("checkpoint.json"))
            .await
            .ok();
        let transcript = tokio::fs::read(&file).await.ok();
        return match admin_transcript_view(transcript, checkpoint, progress) {
            Some(body) => respond(&mut stream, "200 OK", "application/json", &body).await,
            None => {
                respond(
                    &mut stream,
                    "404 Not Found",
                    "text/plain",
                    b"no saved transcript",
                )
                .await
            }
        };
    }

    // Per-session turn ledger: requested vs served model, account, outcome.
    if method == "GET"
        && let Some(rest) = path.strip_prefix("/v1/admin/turns/")
    {
        let authorized = handlers.admin_token.as_ref().is_some_and(|expected| {
            !expected.expose().is_empty()
                && admin_token_hdr
                    .as_ref()
                    .is_some_and(|p| ct_eq(p.as_bytes(), expected.expose().as_bytes()))
        });
        if !authorized {
            return respond(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"admin token required",
            )
            .await;
        }
        let Some((tenant, session)) = rest
            .split_once('/')
            .filter(|(t, s)| valid_session_id(t) && valid_session_id(s))
        else {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"bad session path",
            )
            .await;
        };
        let (root, tenant, session) = (storage_root.clone(), tenant.to_owned(), session.to_owned());
        let entries = tokio::task::spawn_blocking(move || turn_log::read(&root, &tenant, &session))
            .await
            .unwrap_or_default();
        let json = serde_json::to_vec(&entries)?;
        return respond(&mut stream, "200 OK", "application/json", &json).await;
    }

    // Operator log tail, so production can be diagnosed without host access.
    // Always requires a configured admin token.
    if method == "GET" && (path == "/v1/admin/logs" || path.starts_with("/v1/admin/logs?")) {
        let authorized = handlers.admin_token.as_ref().is_some_and(|expected| {
            !expected.expose().is_empty()
                && admin_token_hdr
                    .as_ref()
                    .is_some_and(|p| ct_eq(p.as_bytes(), expected.expose().as_bytes()))
        });
        if !authorized {
            return respond(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"admin token required",
            )
            .await;
        }
        let query = path.split_once('?').map(|(_, q)| q).unwrap_or("");
        let (after, limit) = oplog::parse_query(query);
        let json = serde_json::to_vec(&oplog::tail(after, limit))?;
        return respond(&mut stream, "200 OK", "application/json", &json).await;
    }

    if method == "GET" && path == "/v1/admin/status" {
        if let Some(expected) = &handlers.admin_token {
            match admin_token_hdr {
                None => {
                    return respond(
                        &mut stream,
                        "401 Unauthorized",
                        "text/plain",
                        b"missing admin token",
                    )
                    .await;
                }
                Some(ref provided) if !ct_eq(provided.as_bytes(), expected.expose().as_bytes()) => {
                    return respond(
                        &mut stream,
                        "403 Forbidden",
                        "text/plain",
                        b"invalid admin token",
                    )
                    .await;
                }
                Some(_) => {}
            }
        }
        let mut snap = metrics.lock().unwrap_or_else(|e| e.into_inner()).snapshot(
            handlers
                .admin_token
                .as_ref()
                .is_some_and(|t| !t.expose().is_empty()),
        );
        let proxy_addr = proxy_endpoint
            .strip_prefix("http://")
            .unwrap_or(proxy_endpoint.as_str());
        if let Ok(Ok(mut proxy_sock)) =
            tokio::time::timeout(Duration::from_millis(500), TcpStream::connect(proxy_addr)).await
        {
            let req = format!(
                "GET /v1/vault/summary HTTP/1.1\r\nHost: {proxy_addr}\r\nConnection: close\r\n\r\n"
            );
            if proxy_sock.write_all(req.as_bytes()).await.is_ok()
                && proxy_sock.flush().await.is_ok()
            {
                let mut raw = String::new();
                if tokio::time::timeout(
                    Duration::from_millis(500),
                    proxy_sock.read_to_string(&mut raw),
                )
                .await
                .is_ok()
                    && raw.starts_with("HTTP/1.1 200")
                    && let Some((_, body_str)) = raw.split_once("\r\n\r\n")
                    && let Ok(v) = serde_json::from_str::<serde_json::Value>(body_str)
                    && let Ok(mut tenants) =
                        serde_json::from_value::<Vec<VaultTenantSummary>>(v["tenants"].clone())
                {
                    // Enrich each tenant entry with their account email from disk.
                    for entry in &mut tenants {
                        let meta_path = storage_root
                            .join("tenants")
                            .join(&entry.tenant_id)
                            .join("account.json");
                        if let Ok(raw) = std::fs::read_to_string(&meta_path)
                            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw)
                            && let Some(email) = v["email"].as_str()
                        {
                            entry.email = Some(email.to_string());
                        }
                    }
                    snap.vault = tenants;
                }
            }
        }
        let json = serde_json::to_vec(&snap)?;
        return respond(&mut stream, "200 OK", "application/json", &json).await;
    }

    if method == "POST" && matches!(path, "/v1/admin/drain" | "/v1/admin/undrain") {
        if !handlers.admin_token.as_ref().is_some_and(|expected| {
            !expected.expose().is_empty()
                && admin_token_hdr
                    .as_ref()
                    .is_some_and(|p| ct_eq(p.as_bytes(), expected.expose().as_bytes()))
        }) {
            return respond(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"admin token required",
            )
            .await;
        }
        let draining = path == "/v1/admin/drain";
        metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .draining
            .store(draining, std::sync::atomic::Ordering::Release);
        let body = serde_json::json!({"draining":draining}).to_string();
        return respond(&mut stream, "200 OK", "application/json", body.as_bytes()).await;
    }
    if method == "POST" && path == "/v1/admin/reload" {
        if let Some(expected) = &handlers.admin_token {
            match admin_token_hdr {
                None => {
                    return respond(
                        &mut stream,
                        "401 Unauthorized",
                        "text/plain",
                        b"missing admin token",
                    )
                    .await;
                }
                Some(ref provided) if !ct_eq(provided.as_bytes(), expected.expose().as_bytes()) => {
                    return respond(
                        &mut stream,
                        "403 Forbidden",
                        "text/plain",
                        b"invalid admin token",
                    )
                    .await;
                }
                Some(_) => {}
            }
        }
        let req: ReloadRequest = if body.is_empty() {
            ReloadRequest {
                release_tag: None,
                download_url: None,
            }
        } else {
            let Ok(parsed) = serde_json::from_slice(&body) else {
                return respond(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain",
                    b"invalid reload json",
                )
                .await;
            };
            parsed
        };
        let Some(handler) = handlers.reload_handler else {
            return respond(
                &mut stream,
                "501 Not Implemented",
                "text/plain",
                b"reload handler not configured",
            )
            .await;
        };
        match handler(req).await {
            Ok(detail) => {
                let out = serde_json::json!({ "reloading": true, "detail": detail }).to_string();
                return respond(
                    &mut stream,
                    "202 Accepted",
                    "application/json",
                    out.as_bytes(),
                )
                .await;
            }
            Err(err) => {
                let msg = format!("reload failed: {err}");
                return respond(
                    &mut stream,
                    "500 Internal Server Error",
                    "text/plain",
                    msg.as_bytes(),
                )
                .await;
            }
        }
    }

    if method == "POST" && path == "/v1/auth/exchange" {
        let Some(verifier) = handlers.account_verifier else {
            return respond(
                &mut stream,
                "501 Not Implemented",
                "text/plain",
                b"account verifier not configured",
            )
            .await;
        };
        let Ok(req) = serde_json::from_slice::<AuthExchangeRequest>(&body) else {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"invalid exchange json",
            )
            .await;
        };
        let Ok(tenant_id) = verifier(req.account_token.clone()).await else {
            metrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .auth_rejections += 1;
            return respond(
                &mut stream,
                "401 Unauthorized",
                "text/plain",
                b"invalid account token",
            )
            .await;
        };
        if let Err(error) = validate_byok_snapshot(&req.credentials) {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                error.to_string().as_bytes(),
            )
            .await;
        }
        const GRANT_TTL_SECS: u64 = 3600;
        let grant = signer.issue(&tenant_id, &req.provider, GRANT_TTL_SECS);
        let mut imported_providers = 0usize;
        let mut stored_providers: Vec<String> = Vec::new();
        let proxy_addr = proxy_endpoint
            .strip_prefix("http://")
            .unwrap_or(proxy_endpoint.as_str());
        if !req.oauth_credentials.is_empty() && req.routing.is_none() {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"OAuth metadata requires exact account routing",
            )
            .await;
        }
        if !req.credentials.is_empty() || req.routing.is_some() {
            let Ok(mut proxy_sock) = TcpStream::connect(proxy_addr).await else {
                return respond(
                    &mut stream,
                    "502 Bad Gateway",
                    "text/plain",
                    b"auth proxy unreachable",
                )
                .await;
            };
            let cred_json = req.vault_import_payload()?;
            let http_req = format!(
                "POST /v1/vault/import HTTP/1.1\r\nHost: {proxy_addr}\r\n{}: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                GRANT_HEADER,
                grant.expose(),
                cred_json.len(),
                cred_json
            );
            proxy_sock.write_all(http_req.as_bytes()).await?;
            proxy_sock.flush().await?;
            let mut raw = String::new();
            proxy_sock.read_to_string(&mut raw).await?;
            if !raw.starts_with("HTTP/1.1 200") {
                if let TenantId::Remote(ref id) = tenant_id {
                    onboarding::record_event(
                        &storage_root.join("tenants").join(id),
                        "vault_import_failed",
                        None,
                        &format!("{} · {}", req.provider, raw.lines().next().unwrap_or("")),
                    );
                }
                return respond(
                    &mut stream,
                    "502 Bad Gateway",
                    "text/plain",
                    b"vault import failed",
                )
                .await;
            }
            if let Some((_, body_str)) = raw.split_once("\r\n\r\n")
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(body_str)
                && let Some(arr) = v["providers"].as_array()
            {
                stored_providers = arr
                    .iter()
                    .filter_map(|p| p.as_str().map(String::from))
                    .collect();
            }
            imported_providers = req.credentials.len();
        } else if let Ok(mut proxy_sock) = TcpStream::connect(proxy_addr).await {
            let http_req = format!(
                "GET /v1/vault/providers HTTP/1.1\r\nHost: {proxy_addr}\r\n{}: {}\r\nConnection: close\r\n\r\n",
                GRANT_HEADER,
                grant.expose()
            );
            if proxy_sock.write_all(http_req.as_bytes()).await.is_ok()
                && proxy_sock.flush().await.is_ok()
            {
                let mut raw = String::new();
                if proxy_sock.read_to_string(&mut raw).await.is_ok()
                    && raw.starts_with("HTTP/1.1 200")
                    && let Some((_, body_str)) = raw.split_once("\r\n\r\n")
                    && let Ok(v) = serde_json::from_str::<serde_json::Value>(body_str)
                    && let Some(arr) = v["providers"].as_array()
                {
                    stored_providers = arr
                        .iter()
                        .filter_map(|p| p.as_str().map(String::from))
                        .collect();
                }
            }
        }
        metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tenants_seen
            .insert(tenant_id.as_key().to_string());
        // Persist cosmetic account metadata (email) so the operator dashboard can
        // display it instead of the opaque tenant ID key.
        if let Some(ref email) = req.account_email
            && let TenantId::Remote(ref id) = tenant_id
        {
            let dir = storage_root.join("tenants").join(id);
            let meta = serde_json::json!({ "email": email });
            if let Err(err) = std::fs::create_dir_all(&dir)
                .and_then(|()| std::fs::write(dir.join("account.json"), meta.to_string()))
            {
                crate::gateway::oplog::log(format!(
                    "gateway could not persist account metadata: {err}"
                ));
            }
        }
        if let TenantId::Remote(ref id) = tenant_id {
            onboarding::record_event(
                &storage_root.join("tenants").join(id),
                "grant",
                None,
                &format!(
                    "login · {} · uploaded {} · vault has [{}]",
                    req.provider,
                    imported_providers,
                    stored_providers.join(", ")
                ),
            );
        }
        let out = serde_json::json!({
            "tenant_id": tenant_id.as_key(),
            "provider": req.provider,
            "grant": grant.expose(),
            "expires_in": GRANT_TTL_SECS,
            "imported_providers": imported_providers,
            "stored_providers": stored_providers,
        })
        .to_string();
        return respond(&mut stream, "200 OK", "application/json", out.as_bytes()).await;
    }

    let Some(token) = grant_token else {
        metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .auth_rejections += 1;
        return respond(
            &mut stream,
            "401 Unauthorized",
            "text/plain",
            b"missing tenant grant",
        )
        .await;
    };
    let Ok((tenant_key, grant_provider)) = signer.verify(&token) else {
        metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .auth_rejections += 1;
        return respond(
            &mut stream,
            "403 Forbidden",
            "text/plain",
            b"invalid tenant grant",
        )
        .await;
    };
    let Ok(tenant_id) = TenantId::remote(tenant_key) else {
        return respond(
            &mut stream,
            "403 Forbidden",
            "text/plain",
            b"invalid tenant id",
        )
        .await;
    };
    metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .tenants_seen
        .insert(tenant_id.as_key().to_string());
    // The client grant only proves who is calling. Turns can outlive it (the
    // client renews only when under a minute remains), so mid-turn Auth Proxy
    // calls used to fail with 403. Mint a gateway-internal grant that covers
    // the whole turn. It never leaves this host.
    let internal_grant = signer.issue(&tenant_id, &grant_provider, INTERNAL_TURN_GRANT_TTL_SECS);
    let Ok(ctx) = TenantContext::remote(tenant_id, &storage_root, proxy_endpoint, internal_grant)
    else {
        return respond(
            &mut stream,
            "500 Internal Server Error",
            "text/plain",
            b"store error",
        )
        .await;
    };

    if let Some(rest) = path.strip_prefix("/v1/sessions/") {
        if let Some((session_id, tail)) = rest.split_once("/turns/")
            && let Some(turn_id) = tail.strip_suffix("/progress")
        {
            return cancellation::handle_progress(
                &mut stream,
                &ctx,
                method,
                session_id,
                turn_id,
                &metrics,
            )
            .await;
        }
        if let Some((session_id, tail)) = rest.split_once("/turns/")
            && let Some(turn_id) = tail.strip_suffix("/interleave")
        {
            return cancellation::handle_interleave(
                &mut stream,
                &ctx,
                method,
                session_id,
                turn_id,
                &body,
                &metrics,
            )
            .await;
        }
        if let Some((session_id, tail)) = rest.split_once("/turns/")
            && let Some(turn_id) = tail.strip_suffix("/cancel")
        {
            return cancellation::handle_cancel(
                &mut stream,
                &ctx,
                method,
                session_id,
                turn_id,
                &metrics,
            )
            .await;
        }
        if let Some(session_id) = rest.strip_suffix("/worker") {
            if method != "POST" {
                return respond(
                    &mut stream,
                    "405 Method Not Allowed",
                    "text/plain",
                    b"method not allowed",
                )
                .await;
            }
            if !valid_session_id(session_id) {
                return respond(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain",
                    b"invalid session id",
                )
                .await;
            }
            if let Err(missing) =
                check_capabilities(capabilities_header.as_deref(), &[CAP_EXEC_WORKER_V1])
            {
                let err_body = serde_json::json!({
                    "error": "missing_capabilities",
                    "missing": missing,
                    "required": [CAP_EXEC_WORKER_V1],
                })
                .to_string();
                return respond(
                    &mut stream,
                    "426 Upgrade Required",
                    "application/json",
                    err_body.as_bytes(),
                )
                .await;
            }
            if upgrade_proto.as_deref() != Some(WORKER_UPGRADE_PROTOCOL) {
                return respond(
                    &mut stream,
                    "426 Upgrade Required",
                    "text/plain",
                    b"expected Upgrade: jcode-exec-worker",
                )
                .await;
            }
            let Some(attach) = handlers.worker_attach else {
                return respond(
                    &mut stream,
                    "501 Not Implemented",
                    "text/plain",
                    b"worker attach handler not configured",
                )
                .await;
            };
            // Only on-demand clients promise not to reconnect automatically on EOF.
            let idle = capabilities_header
                .as_deref()
                .is_some_and(|caps| caps.split(',').any(|cap| cap.trim() == CAP_IDLE_CLOSE_V1))
                .then(|| {
                    metrics
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .idle
                        .track(ctx.tenant_id.as_key(), session_id, false)
                })
                .flatten();
            let shutdown = if idle.is_some() {
                let socket = stream.into_std()?;
                let control = socket.try_clone()?;
                stream = TcpStream::from_std(socket)?;
                Some(control)
            } else {
                None
            };
            let switch_resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: {WORKER_UPGRADE_PROTOCOL}\r\nConnection: Upgrade\r\n\r\n"
            );
            stream.write_all(switch_resp.as_bytes()).await?;
            stream.flush().await?;
            let connection = {
                let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
                m.worker_opened(WorkerSnapshot {
                    tenant_id: ctx.tenant_id.as_key().to_string(),
                    session_id: session_id.to_string(),
                    workdir: workdir_header.clone(),
                    connected_at_unix_s: now_unix_s(),
                    idle_since_unix_s: None,
                })
            };
            let attached = attach(
                ctx,
                session_id.to_string(),
                stream,
                workdir_header,
                env_name_header,
                client_env_header,
            );
            tokio::pin!(attached);
            if let (Some(idle), Some(socket)) = (idle, shutdown) {
                tokio::select! {
                    () = &mut attached => {},
                    result = idle.close_when_idle(socket) => {
                        if let Err(error) = result { crate::gateway::oplog::log(format!("gateway idle shutdown: {error}")); }
                        attached.await;
                    }
                }
            } else {
                attached.await;
            }
            metrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .worker_closed(connection);
            return Ok(());
        }
        if let Some(session_id) = rest
            .strip_suffix("/turn")
            .or_else(|| rest.strip_suffix("/resume"))
        {
            if rest.ends_with("/resume") != migration.resume.is_some()
                || (migration.resume.is_some()
                    && (!migration.enabled || turn_id_header.is_none() || supersede_stale_turn))
            {
                return respond(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain",
                    b"invalid handoff headers",
                )
                .await;
            }
            if method != "POST" {
                return respond(
                    &mut stream,
                    "405 Method Not Allowed",
                    "text/plain",
                    b"method not allowed",
                )
                .await;
            }
            if !valid_session_id(session_id) {
                return respond(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain",
                    b"invalid session id",
                )
                .await;
            }
            let errors = turns::TurnErrorSink {
                tenant: ctx.tenant_id.as_key(),
                session: session_id,
                metrics: &metrics,
            };
            if let Err(missing) =
                check_capabilities(capabilities_header.as_deref(), &[CAP_TURNS_V1])
            {
                let err_body = serde_json::json!({
                    "error": "missing_capabilities",
                    "missing": missing,
                    "required": [CAP_TURNS_V1],
                })
                .to_string();
                return errors
                    .send(
                        &mut stream,
                        "426 Upgrade Required",
                        "application/json",
                        err_body.as_bytes(),
                        "missing required turn capabilities",
                    )
                    .await;
            }
            let max_rpm = handlers
                .max_turns_per_minute
                .unwrap_or(MAX_TURNS_PER_MINUTE);
            let allowed = metrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .check_rate_limit(ctx.tenant_id.as_key(), max_rpm);
            if !allowed {
                return errors
                    .plain(
                        &mut stream,
                        "429 Too Many Requests",
                        "tenant rate limit exceeded",
                    )
                    .await;
            }
            return handle_live_turn(
                &mut stream,
                &ctx,
                session_id,
                &body,
                turn_id_header.as_deref(),
                version_header.as_deref(),
                os_header,
                handlers.turn_executor,
                supersede_stale_turn,
                stream_turn,
                migration,
                metrics,
            )
            .await;
        }
        let session_id = rest;
        if !valid_session_id(session_id) {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"invalid session id",
            )
            .await;
        }
        let rel = format!("sessions/{session_id}.json");
        match method {
            "PUT" => match ctx.store.write_scoped(&rel, &body) {
                Ok(_) => {
                    return respond(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        br#"{"saved":true}"#,
                    )
                    .await;
                }
                Err(_) => {
                    return respond(
                        &mut stream,
                        "500 Internal Server Error",
                        "text/plain",
                        b"write failed",
                    )
                    .await;
                }
            },
            "GET" => match ctx.store.read_scoped(&rel) {
                Ok(data) => return respond(&mut stream, "200 OK", "application/json", &data).await,
                Err(_) => {
                    return respond(&mut stream, "404 Not Found", "text/plain", b"not found").await;
                }
            },
            _ => {
                return respond(
                    &mut stream,
                    "405 Method Not Allowed",
                    "text/plain",
                    b"method not allowed",
                )
                .await;
            }
        }
    }

    respond(&mut stream, "404 Not Found", "text/plain", b"not found").await
}

fn default_provider() -> String {
    "anthropic".to_string()
}

#[cfg(test)]
mod tests;
