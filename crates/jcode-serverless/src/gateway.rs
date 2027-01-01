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

mod admin_session;
mod cancellation;
mod inference_log;
pub use inference_log::{InferenceCursor, InferenceLog, InferenceStep};
mod client_identity;
pub mod client_view;
mod continuity;
mod disk;
mod environments;
pub use environments::{EnvironmentActivity, ExecutionTarget, ExecutionWork};
mod github;
mod github_oauth;
pub use github::GitHubCommand;
pub mod handoff;
mod hardware;
pub mod upgrade;
pub use hardware::TenantHardwareSnapshot;
mod idle;
mod inventory;
mod metrics;
mod mobile;
mod mobile_device;
mod mobile_http;
mod workspace_access;
pub use mobile_device::{
    DeviceCheck, DeviceLease, DeviceScope, MOBILE_DEVICE_PATH, MOBILE_DEVICE_PROTOCOL,
    MOBILE_SHARE_HEADER, MobileDevice, MobileDeviceHandler, valid_device_name, valid_mobile_id,
};
pub use mobile_http::{AccountCheckUnavailable, MobileWorkspace};
mod onboarding;
pub mod oplog;
pub use onboarding::{
    ExperienceFeedback, OnboardingEvent, TenantOnboardingSnapshot, submit_feedback,
};
mod response_usage;
mod serving;
mod session_cost;
pub use response_usage::{RESPONSE_USAGE_HEADER, ResponseUsage, SESSION_API_COST_HEADER};
pub use session_cost::live_api_cost_reporter;
mod session_file;
pub mod session_index;
mod session_usage;
pub use serving::{live_serving_reporter, report_live_served_account, valid_served_model};
mod turn_log;
pub use session_usage::resolutions::ErrorResolution;
pub use session_usage::{SessionErrorSnapshot, SessionUsageSnapshot, TurnUsage};
pub use turn_log::TurnLogEntry;
mod turn_stream;
mod turns;
pub use turns::VaultRouteError;
mod upload;
mod usage;
mod vault_exchange;
mod vault_routes;
mod worker;
use admin_session::{admin_awaiting_admission, admin_session_path};
pub use cancellation::{
    InterleaveRequest, LiveBashHandoff, LiveInterleaves, LiveTurnEvent, LiveTurnProgress,
    LiveVaultSync, live_event_reporter, live_execution_reporter, live_interleave_receiver,
    live_interleave_taker, live_text_reporter, live_usage_reporter, live_video_preview_reporter,
    live_worker_reporter, report_live_usage,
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
pub use vault_routes::{LiveVaultRoutes, account_oauth_mode};

pub const WORKER_UPGRADE_PROTOCOL: &str = "jcode-exec-worker";
/// Fixed request and legacy boot grant. Metered BYOK lookups use short grants.
const FIXED_PROXY_GRANT_TTL_SECS: u64 = 24 * 3600;
pub const WORKDIR_HEADER: &str = "x-jcode-workdir";
/// Name of the execution environment a worker provides (e.g. laptop hostname).
pub const ENV_NAME_HEADER: &str = "x-jcode-env";
pub const ADMIN_TOKEN_HEADER: &str = "x-jcode-admin-token";
// A tool image can be 20 MiB before base64 encoding. Allow that image plus
// structured conversation history, while keeping every request strictly bounded.
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_HEADER_LINES: usize = 64;
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(15);
/// Baseline rate for the initial deadline. A fixed 15 s deadline
/// rejected multi-MiB conversation bodies from phones on slow uplinks.
const MIN_BODY_BYTES_PER_SEC: u64 = 64 * 1024;

/// Body deadline scaled to its declared size: 15 s plus time at 64 KiB/s.
/// Bounded by MAX_BODY_BYTES (527 seconds at the 32 MiB limit).
fn body_read_timeout(content_length: usize) -> Duration {
    REQUEST_READ_TIMEOUT + Duration::from_secs(content_length as u64 / MIN_BODY_BYTES_PER_SEC)
}
const MAX_TURNS_PER_MINUTE: usize = 60;

/// The model used by an unpinned, validated BYOK provider. Direct Cloud needs
/// the same answer before the first prompt, without constructing an executor.
pub fn byok_default_model(provider: &str) -> String {
    let (key, fallback) = if provider == "openai" {
        (
            "JCODE_SERVERLESS_OPENAI_MODEL",
            jcode_provider_core::DEFAULT_OPENAI_MODEL,
        )
    } else {
        debug_assert_eq!(provider, "anthropic");
        (
            "JCODE_SERVERLESS_ANTHROPIC_MODEL",
            jcode_provider_core::DEFAULT_CLAUDE_MODEL,
        )
    };
    jcode_env::var(key).unwrap_or_else(|_| fallback.to_owned())
}

/// Saved transcripts are only written when a turn completes. Merge the turn
/// checkpoint so sessions whose first (or latest) turn is still running, or
/// died mid-turn, still show their conversation including the pending prompt.
fn admin_transcript_view(
    (tenant, session): (&str, &str),
    transcript: Option<Vec<u8>>,
    checkpoint: Option<Vec<u8>>,
    progress: Option<LiveTurnProgress>,
    view: Option<client_view::ClientView>,
) -> Option<Vec<u8>> {
    let checkpoint: Option<serde_json::Value> =
        checkpoint.and_then(|b| serde_json::from_slice(&b).ok());
    let unfinished = checkpoint
        .as_ref()
        .and_then(|c| c.get("unfinished").or_else(|| c.get("in_flight")))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or_default();
    let pending = checkpoint
        .as_ref()
        .filter(|_| unfinished || transcript.is_none());
    let mut saved: serde_json::Value = match &transcript {
        Some(bytes) => serde_json::from_slice(bytes).ok()?,
        None => serde_json::json!({ "turns": [] }),
    };
    if let Some(obj) = saved.as_object_mut() {
        session_file::remove_receipts(obj);
        // A user-supplied session file cannot stand in for a client report.
        obj.remove("client_view");
        if let Some(view) = &view {
            obj.insert("client_view".into(), serde_json::to_value(view).ok()?);
        }
        let awaiting_admission =
            pending.is_some_and(|cp| admin_awaiting_admission(tenant, session, cp));
        // Saved transcripts can be uploaded by clients. Never trust queue fields there.
        obj.remove("pending_dispatch");
        obj.remove("pending_turn_id");
        obj.insert("awaiting_admission".into(), awaiting_admission.into());
    }
    let encode = |mut view| {
        session_index::redact_replay(&mut view);
        serde_json::to_vec(&view).ok()
    };
    let Some(cp) = pending else {
        return (transcript.is_some() || view.is_some())
            .then(|| encode(saved))
            .flatten();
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
        return (transcript.is_some() || view.is_some())
            .then(|| encode(saved))
            .flatten();
    }
    // The viewer prefers `context.history`; drop the stale one so the merged
    // relay history (which includes the pending turn) is shown.
    if let Some(obj) = saved.as_object_mut() {
        obj.remove("context");
        obj.insert("relay_history".into(), serde_json::Value::Array(history));
        obj.insert("in_flight".into(), unfinished.into());
        // Only this generation's registry can supply live progress.
        obj.insert("live_progress".into(), serde_json::json!(progress));
        obj.insert("turn_started_at".into(), cp["updated_at_unix_s"].clone());
    }
    encode(saved)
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
use client_identity::{CLIENT_OS_HEADER, client_env, client_os, client_version};
pub const TURN_ID_HEADER: &str = "x-jcode-turn-id";
/// UUID of the exact turn left behind by a crashed client. Legacy clients sent
/// `1` whenever their own process was idle, even if another window was live.
pub const SUPERSEDE_STALE_TURN_HEADER: &str = "x-jcode-supersede-stale-turn";
/// Client opt-in for a `text/event-stream` turn response: live text and token
/// events, then one terminal `done` or `error` event. Older gateways ignore it
/// and reply with plain JSON, which clients detect by content type.
pub const STREAM_TURN_HEADER: &str = "x-jcode-stream-turn";
/// Older /result clients reject unknown receipt fields. Only a value of `1`
/// opts this read into serving-model metadata. POST and /progress are additive.
pub const SERVING_MODEL_HEADER: &str = "x-jcode-serving-model";
/// Native recovery: a passive worker proof or an already delivered SSE prefix.
/// Older gateways ignore this request and return the full snapshot.
pub const PROGRESS_FROM_HEADER: &str = "x-jcode-progress-from";

mod capabilities;
pub use capabilities::{
    CAP_ACCOUNT_ROUTING_V1, CAP_BASH_TERMINAL_V1, CAP_ENV_SANDBOX_V1, CAP_ENV_STATUS_V1,
    CAP_EXACT_ROUTE_V1, CAP_EXEC_WORKER_V1, CAP_IDLE_CLOSE_V1, CAP_INFERENCE_JOBS_V1,
    CAP_JARVIS_V1, CAP_LIVE_OAUTH_V1, CAP_LIVE_VAULT_ROUTES_V1, CAP_MOBILE_CLOUD_V1,
    CAP_MOBILE_DEVICE_V1, CAP_NATIVE_CONTINUITY_V1, CAP_OUTPUT_CHUNK_V1, CAP_OWNER_DEVICE_V1,
    CAP_PROBE_ENV_V1, CAP_RUN_HOOK_V1, CAP_SANDBOX_GITHUB_V1, CAP_TOOL_SCOPE_V1,
    CAP_TURN_BACKGROUND_V1, CAP_TURN_CANCEL_V1, CAP_TURN_CONTEXT_V1, CAP_TURN_CONTROLS_V1,
    CAP_TURN_PROGRESS_V1, CAP_TURN_RECOVERY_V1, CAP_TURN_STREAM_V1, CAP_TURNS_V1,
    CAP_VIDEO_INPUT_V1, CAP_WORKER_CALLBACKS_V1, CAP_WORKER_INFERENCE_V1, HOSTED_NO_REPLAY,
    SERVER_SUPPORTED_CAPABILITIES, check_capabilities,
};

mod turn_types;
pub use turn_types::{JarvisMode, ToolScope, TurnContext, TurnRequest, TurnResult, TurnRoute};

/// Acquire executor resources after session admission but before charging usage.
/// The returned guard stays alive until execution completes or is cancelled.
pub type TurnAdmission = Arc<
    dyn Fn(
            TenantContext,
            String,
        ) -> Pin<Box<dyn Future<Output = Result<Arc<dyn Send + Sync>>> + Send>>
        + Send
        + Sync,
>;

pub type TurnExecutor = Arc<
    dyn Fn(
            TenantContext,
            String,
            TurnRequest,
        ) -> Pin<Box<dyn Future<Output = Result<TurnResult>> + Send>>
        + Send
        + Sync,
>;

/// Features offered on this specific upgraded connection. A turn's header,
/// a version number or a previous binding is not sufficient.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct WorkerCapabilities {
    /// The device's per-attachment nonce participates in the recovery fingerprint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inference_pin: Option<[u8; 16]>,
    /// Only the original authenticated Binding owns this generation. A new
    /// ordinary attach, even with an identical offer, gets a different link.
    #[serde(skip)]
    pub inference_link: Option<uuid::Uuid>,
    pub probe: bool,
    // Preserve the recovery fingerprint for older workers across a roll.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bash_terminal: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub status: bool,
}

pub type WorkerAttachHandler = Arc<
    dyn Fn(
            TenantContext,
            String,
            TcpStream,
            Option<String>,
            Option<String>,
            Option<String>,
            WorkerCapabilities,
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

/// Called under the tenant's shared account-health lock. Only the credential
/// kind crosses this boundary, not the name of the selected vault account.
pub type MobileOAuth = fn(
    &crate::TenantStore,
    &jcode_provider_core::VaultRoutingManifest,
    &str,
) -> Result<Option<bool>>;

#[derive(Clone, Default)]
pub struct GatewayHandlers {
    /// Discover provider-default models only for slots reported by this tenant's vault.
    pub mobile_models: Option<fn(&[String]) -> Vec<jcode_harness_api::ModelRouteInfo>>,
    /// Preview the unpinned route without fetching a credential or starting a turn.
    pub mobile_oauth: Option<MobileOAuth>,
    pub turn_admission: Option<TurnAdmission>,
    pub turn_executor: Option<TurnExecutor>,
    pub worker_attach: Option<WorkerAttachHandler>,
    /// Deliberate laptop shares, never regular session workers.
    pub mobile_device: Option<MobileDeviceHandler>,
    /// Verifies a Jcode account token for grant exchange and live sandbox access.
    pub account_verifier: Option<AccountVerifier>,
    /// Triggered by authenticated `POST /v1/admin/reload` (e.g. from a GitHub Release webhook).
    pub reload_handler: Option<ReloadHandler>,
    /// When set, `GET /v1/admin/status` and `POST /v1/admin/reload` require `X-Jcode-Admin-Token` matching this secret.
    pub admin_token: Option<SecretString>,
    /// Optional override for per-tenant turns/minute rate limit (defaults to 60).
    pub max_turns_per_minute: Option<usize>,
}

pub use inventory::scan_inflight_checkpoints;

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
        #[cfg(target_os = "linux")]
        if !recovery_enabled(recover.as_deref()) && addr.ip() == std::net::Ipv4Addr::LOCALHOST {
            initial_metrics.phone_peers = continuity::phone::Peers::configured(
                operator_setting("JCODE_SERVERLESS_PHONE_PEERS")?.as_deref(),
                addr.port(),
            )?;
        }
        let idle = idle::Policy::parse(operator_setting("JCODE_SERVERLESS_IDLE_CLOSE_SECS")?)?;
        if !cfg!(test) {
            initial_metrics.session_usage.start_release_refresh();
        }
        handlers.turn_executor = handlers.turn_executor.take().map(|executor| {
            let executor = TenantContext::with_turn_grants(
                initial_metrics.hardware.wrap(executor),
                signer.clone(),
            );
            match (&handlers.mobile_device, &handlers.account_verifier) {
                (Some(_), Some(verify)) => {
                    MobileWorkspace::with_device_renewal(executor, verify.clone())
                }
                _ => executor,
            }
        });
        initial_metrics.idle = idle.clone();
        let metrics = Arc::new(StdMutex::new(initial_metrics));

        // Only unclaimed queue records can be recovered. An interrupted agent
        // may already have sent a tool request before reporting any progress.
        if !recovered.is_empty()
            && let Some(executor) = handlers.turn_executor.clone()
        {
            let storage_root_bg = storage_root.clone();
            let proxy_endpoint_bg = proxy_endpoint.clone();
            let signer_bg = signer.clone();
            let recovery_metrics = metrics.clone();
            let admission = handlers.turn_admission.clone();
            tokio::spawn(async move {
                for cp in recovered {
                    // Never bootstrap a proxy grant from a request field. The
                    // saved proof is checked again under the session lease.
                    let Some(grant_provider) = cp.grant_provider.as_deref() else {
                        continue;
                    };
                    let tid = match TenantId::remote(&cp.tenant_id) {
                        Ok(tid) => tid,
                        Err(error) => {
                            crate::gateway::oplog::log(format!(
                                "gateway checkpoint tenant invalid: {error:#}"
                            ));
                            continue;
                        }
                    };
                    let ctx = match TenantContext::hosted(
                        tid,
                        &storage_root_bg,
                        proxy_endpoint_bg.clone(),
                        &signer_bg,
                        grant_provider,
                        FIXED_PROXY_GRANT_TTL_SECS,
                    ) {
                        Ok(ctx) => ctx,
                        Err(error) => {
                            crate::gateway::oplog::log(format!(
                                "gateway checkpoint store unavailable: {error:#}"
                            ));
                            continue;
                        }
                    };
                    let _turn = idle.track(ctx.tenant_id().as_key(), &cp.session_id, true);
                    if let Err(error) = turns::resume_checkpoint(
                        ctx,
                        cp,
                        &executor,
                        admission.as_ref(),
                        &recovery_metrics,
                    )
                    .await
                    {
                        crate::gateway::oplog::log(format!(
                            "gateway checkpoint recovery failed: {error:#}"
                        ));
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
    crate::isolation::valid_component(id.as_bytes())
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

    // This is not a tenant API. Only a currently executing sandbox command
    // has a relay ticket. Never interpret it as a Jcode account or vault grant.
    if let Some(route) = path.strip_prefix(github::PREFIX) {
        let relay = metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .github
            .clone();
        return relay.serve(reader, method, route).await;
    }

    let mut grant_token: Option<String> = None;
    let mut turn_account = None;
    let github_auth = path.starts_with(github_oauth::PREFIX);
    let mut github_length = None;
    let mut device_headers = mobile_device::Headers::default();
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
    let mut supersede_stale_turn = None;
    let mut stream_turn = false;
    let mut receipts = response_usage::ReceiptHeaders::default();
    let mut migration = handoff::Headers::default();
    let mut saw_handoff = false;
    let mut viewer = continuity::Viewer::default();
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
            if github_auth && !github_oauth::record_header(&mut github_length, &key, val) {
                return github_oauth::bad_request(&mut stream).await;
            }
            if path == MOBILE_DEVICE_PATH && !device_headers.record(&key, val) {
                return respond(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain",
                    b"invalid device headers",
                )
                .await;
            }
            if key == "authorization" {
                if method != "POST"
                    || !(path == MOBILE_DEVICE_PATH
                        || path == github_oauth::TOKEN
                        || matches!(
                            path,
                            "/v1/mobile/turn" | "/v1/mobile/resume" | "/v1/mobile/native-turn"
                        )
                        || (path.starts_with("/v1/sessions/")
                            && (path.ends_with("/turn")
                                || path.ends_with("/scoped-turn")
                                || path.ends_with("/workspace-resume")
                                || path.ends_with("/scoped-workspace-resume"))))
                {
                    return respond(
                        &mut stream,
                        "400 Bad Request",
                        "text/plain",
                        b"unexpected authorization",
                    )
                    .await;
                }
                let Some(value) = val.strip_prefix("Bearer ").filter(|s| {
                    turn_account.is_none()
                        && !s.is_empty()
                        && s.len() <= 4096
                        && s.bytes().all(|b| b.is_ascii_graphic())
                }) else {
                    return respond(
                        &mut stream,
                        "400 Bad Request",
                        "text/plain",
                        b"invalid authorization",
                    )
                    .await;
                };
                turn_account = Some(SecretString::new(value));
            } else if key.starts_with("x-jcode-continuity-")
                || matches!(
                    key.as_str(),
                    "x-jcode-phone-local"
                        | "x-jcode-phone-tool-intents"
                        | "x-jcode-phone-tool-metrics"
                )
            {
                if !viewer.record(&key, val) {
                    return respond(
                        &mut stream,
                        "400 Bad Request",
                        "text/plain",
                        b"invalid continuity header",
                    )
                    .await;
                }
            } else if key == GRANT_HEADER {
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
            } else if key == upgrade::HEADER {
                let Some(protocol) = upgrade::offer(val).filter(|_| migration.protocol.is_none())
                else {
                    if github_auth {
                        return github_oauth::bad_request(&mut stream).await;
                    }
                    return respond(
                        &mut stream,
                        "400 Bad Request",
                        "text/plain",
                        b"invalid connection protocol",
                    )
                    .await;
                };
                migration.protocol = Some(protocol);
            } else if key == "x-jcode-handoff" {
                if std::mem::replace(&mut saw_handoff, true) {
                    return respond(
                        &mut stream,
                        "400 Bad Request",
                        "text/plain",
                        b"ambiguous handoff",
                    )
                    .await;
                }
                migration.enabled = val == "v1";
            } else if key == "x-jcode-resume" {
                if migration.resume.replace(val.to_owned()).is_some() {
                    return respond(
                        &mut stream,
                        "400 Bad Request",
                        "text/plain",
                        b"ambiguous handoff",
                    )
                    .await;
                }
            } else if key == TURN_ID_HEADER {
                if turn_id_header.is_some() {
                    return respond(
                        &mut stream,
                        "400 Bad Request",
                        "text/plain",
                        b"duplicate turn id",
                    )
                    .await;
                }
                turn_id_header = Some(val.to_string());
            } else if key == SUPERSEDE_STALE_TURN_HEADER {
                supersede_stale_turn = Some(val.to_owned());
            } else if key == STREAM_TURN_HEADER {
                stream_turn = val == "1";
            } else if key == PROGRESS_FROM_HEADER {
                receipts.set_progress_read(val);
            } else if key == SERVING_MODEL_HEADER {
                receipts.serving_model = val == "1";
            } else if key == "x-jcode-execution-environments" {
                receipts.set_execution_environments(val);
            } else if key == RESPONSE_USAGE_HEADER {
                receipts.set_response_usage(val);
            } else if key == SESSION_API_COST_HEADER {
                receipts.set_session_api_cost(val);
            } else if key == "content-length" {
                content_length = val.parse().unwrap_or(0);
            }
        }
    }
    if (viewer.tool_intents || viewer.tool_metrics)
        && !(viewer.mobile
            && method == "GET"
            && path.starts_with("/v1/sessions/")
            && path.ends_with("/continuity"))
    {
        return respond(
            &mut stream,
            "400 Bad Request",
            "text/plain",
            b"invalid tool preview request",
        )
        .await;
    }
    if path.starts_with("/v1/client-view/") && content_length > client_view::MAX_BYTES {
        drop(reader);
        return respond(
            &mut stream,
            "413 Payload Too Large",
            "text/plain",
            b"client view too large",
        )
        .await;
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
    let turn_route = path
        .strip_prefix("/v1/sessions/")
        .and_then(|rest| rest.rsplit_once('/'))
        .filter(|(_, action)| {
            matches!(
                *action,
                "turn"
                    | "resume"
                    | "scoped-turn"
                    | "scoped-resume"
                    | "workspace-resume"
                    | "scoped-workspace-resume"
            )
        });
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        // This local check grants upload time only. Verify again after reading
        // the body, including expiry, before creating any tenant state.
        let allow_grace = content_length > upload::PROGRESS_BYTES
            && method == "POST"
            && turn_route.is_some_and(|(session, _)| valid_session_id(session))
            && grant_token
                .as_deref()
                .is_some_and(|token| signer.verify(token).is_ok());
        if !upload::read_body(&mut reader, &mut body, allow_grace).await {
            drop(reader);
            return respond(
                &mut stream,
                "408 Request Timeout",
                "text/plain",
                b"body read timeout",
            )
            .await;
        }
    }
    drop(reader);

    if github_auth {
        let broker = metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .github_oauth
            .clone();
        return github_oauth::serve(
            &mut stream,
            method,
            path,
            body,
            turn_account,
            handlers.account_verifier,
            broker,
        )
        .await;
    }

    if method == "GET" && path == "/health" {
        let body = serde_json::json!({
            "ok": true,
            "runtime": upgrade::Runtime::current(),
            "capabilities": capabilities::advertised(&handlers),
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
        let Some((tenant, session, file)) = admin_session_path(&storage_root, rest) else {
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
        let progress = registry.admin_progress(tenant, session);
        return admin_session::serve(&mut stream, storage_root, file, tenant, session, progress)
            .await;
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
        let authenticated = handlers
            .admin_token
            .as_ref()
            .is_some_and(|t| !t.expose().is_empty());
        let (mut snap, projection) = {
            let mut metrics = metrics.lock().unwrap_or_else(|e| e.into_inner());
            (
                metrics.snapshot(authenticated),
                authenticated.then(|| metrics.session_usage.projection.clone()),
            )
        };
        if let Some(projection) = projection {
            session_usage::resolutions::annotate(
                storage_root.clone(),
                projection,
                &mut snap.session_usage,
            )
            .await?;
        }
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

    if method == "POST"
        && matches!(
            path,
            "/v1/admin/drain" | "/v1/admin/undrain" | "/v1/admin/error-resolution"
        )
    {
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
        if path == "/v1/admin/error-resolution" {
            return session_usage::resolutions::serve(&mut stream, storage_root, &body).await;
        }
        let draining = path == "/v1/admin/drain";
        let Ok(target) = upgrade::drain_target(draining, &body) else {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"invalid upgrade target",
            )
            .await;
        };
        metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .change_route(draining, target.clone());
        let mut state = serde_json::json!({"draining":draining});
        if let Some(target) = target {
            state["target"] = serde_json::to_value(target)?;
        }
        let body = state.to_string();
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
        let verified = verifier(req.account_token.clone()).await;
        if req.provider == "worker"
            && verified
                .as_ref()
                .is_err_and(|e| e.is::<AccountCheckUnavailable>())
        {
            return respond(
                &mut stream,
                "503 Service Unavailable",
                "text/plain",
                b"account check unavailable",
            )
            .await;
        }
        let Ok(tenant_id @ TenantId::Remote(_)) = verified else {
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
        // A grant exchange is not an explicit logout. Older relays can submit
        // an empty manifest at startup. Forwarding that to AuthProxy would
        // revoke every credential, including those in use by other sessions.
        // Credential-free renewals and worker grants omit routing entirely.
        if req.routing.is_some() && req.credentials.is_empty() {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"Cannot replace the vault with an empty account snapshot during sign-in.",
            )
            .await;
        }
        if let Err(error) = validate_byok_snapshot(&req.credentials) {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                error.to_string().as_bytes(),
            )
            .await;
        }
        if crate::auth_proxy::validate_upload(
            &req.credentials,
            req.routing.as_ref(),
            &req.oauth_credentials,
        )
        .is_err()
        {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"Invalid account routing or credential metadata. Sync your logins again. No credentials changed.",
            )
            .await;
        }
        let store = crate::TenantStore::for_tenant(&storage_root, tenant_id.clone())?;
        use workspace_access::GRANT_TTL_SECS;
        let grant = signer.issue(&tenant_id, &req.provider, GRANT_TTL_SECS);
        let mut imported_providers = 0usize;
        let mut stored_providers: Vec<String> = Vec::new();
        let proxy_addr = proxy_endpoint
            .strip_prefix("http://")
            .unwrap_or(proxy_endpoint.as_str());
        if !req.credentials.is_empty() || req.routing.is_some() {
            // An exchange replaces the entire vault, even when the caller
            // only has one login. Hold the gate through AuthProxy's reply.
            let import = match vault_routes::begin_import(&store, &req).await {
                Ok(Some(guard)) => guard,
                Ok(None) => return respond(
                    &mut stream,
                    "409 Conflict",
                    "text/plain",
                    b"Sign-in would remove an account in use by a hosted turn. Sync all active logins or wait for the turn to finish. No credentials changed.",
                ).await,
                Err(_) => return respond(
                    &mut stream,
                    "503 Service Unavailable",
                    "text/plain",
                    b"Could not verify active hosted accounts. No credentials changed.",
                ).await,
            };
            let published = vault_exchange::publish(proxy_addr, &grant, &req, import).await;
            stored_providers = match published {
                Ok(providers) => providers,
                Err(error) => {
                    let message = error.message();
                    onboarding::record_event(&store, "vault_import_failed", None, &message);
                    return respond(
                        &mut stream,
                        error.status(),
                        "text/plain",
                        message.as_bytes(),
                    )
                    .await;
                }
            };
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
        if let Some(ref email) = req.account_email {
            let meta = serde_json::json!({ "email": email });
            if let Err(err) = store.replace_scoped("account.json", meta.to_string().as_bytes()) {
                crate::gateway::oplog::log(format!(
                    "gateway could not persist account metadata: {err}"
                ));
            }
        }
        onboarding::record_event(
            &store,
            "grant",
            None,
            &format!(
                "login · {} · uploaded {} · vault has [{}]",
                req.provider,
                imported_providers,
                stored_providers.join(", ")
            ),
        );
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
    let Ok((tenant_key, grant_provider, grant_expires)) = signer.verify_with_expiry(&token) else {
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
    if path == MOBILE_DEVICE_PATH {
        if method != "POST" || grant_provider != "worker" {
            return respond(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"device grant required",
            )
            .await;
        }
        drop(token);
        return device_headers
            .upgrade(
                stream,
                tenant_id,
                turn_account,
                grant_expires,
                handlers,
                metrics,
            )
            .await;
    }
    // This fixed grant serves ordinary requests, not the lifetime of a turn.
    // Only the metered executor can renew the authenticated grant's exact scope.
    let Ok(mut ctx) = TenantContext::hosted(
        tenant_id,
        &storage_root,
        proxy_endpoint,
        &signer,
        &grant_provider,
        FIXED_PROXY_GRANT_TTL_SECS,
    ) else {
        return respond(
            &mut stream,
            "500 Internal Server Error",
            "text/plain",
            b"store error",
        )
        .await;
    };
    ctx.grant_provider = Some(grant_provider.clone());

    // Health can race cutover. Only gate new execution requests, never Stop,
    // receipt lookup, interleave or other controls for an existing owner.
    if method == "POST"
        && (turn_route.is_some()
            || matches!(
                path,
                "/v1/mobile/turn" | "/v1/mobile/resume" | "/v1/mobile/native-turn"
            ))
    {
        let offered = migration.protocol.unwrap_or(1);
        let runtime = upgrade::Runtime::current();
        if !runtime.accepts(offered) {
            let error = serde_json::json!({"error":"client_upgrade_required", "message":runtime.instruction(offered),"runtime":runtime});
            return respond(
                &mut stream,
                "426 Upgrade Required",
                "application/json",
                error.to_string().as_bytes(),
            )
            .await;
        }
    }

    if method == "POST"
        && matches!(
            path,
            "/v1/mobile/cloud" | "/v1/mobile/turn" | "/v1/mobile/resume" | "/v1/mobile/native-turn"
        )
    {
        let native = path == "/v1/mobile/native-turn";
        let direct = matches!(path, "/v1/mobile/turn" | "/v1/mobile/resume");
        if (path == "/v1/mobile/resume") != migration.resume.is_some()
            || (direct
                && saw_handoff
                && !(migration.enabled
                    && stream_turn
                    && migration.protocol.is_some_and(|v| v >= 2)
                    && viewer.revision.is_none()
                    && supersede_stale_turn.is_none()
                    && capabilities_header.as_deref().is_some_and(|raw| {
                        let offers = |name| raw.split(',').any(|cap| cap.trim() == name);
                        offers(upgrade::MOBILE)
                            && !offers(CAP_SANDBOX_GITHUB_V1)
                            && !offers("mobile.voice.v1")
                    })))
            || (migration.resume.is_some() && !migration.enabled)
        {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"invalid mobile handoff",
            )
            .await;
        }
        migration.grant_expires = grant_expires;
        migration.workspace = direct && migration.enabled;
        if native
            && (stream_turn
                || migration.enabled
                || migration.resume.is_some()
                || supersede_stale_turn.is_some()
                || viewer.revision.is_some()
                || !capabilities_header.as_deref().is_some_and(|raw| {
                    raw.split(',')
                        .any(|cap| cap.trim() == CAP_NATIVE_CONTINUITY_V1)
                }))
        {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"invalid native submission headers",
            )
            .await;
        }
        return mobile_http::handle(
            &mut stream,
            &ctx,
            &grant_provider,
            &body,
            handlers,
            metrics,
            (path != "/v1/mobile/cloud").then_some(mobile_http::Submission {
                migration,
                native,
                grant_expires,
                account: turn_account,
                inline_html: mobile_http::inline_html_requested(capabilities_header.as_deref()),
                github: capabilities_header.as_deref().is_some_and(|raw| {
                    raw.split(',')
                        .any(|cap| cap.trim() == CAP_SANDBOX_GITHUB_V1)
                }),
                turn_id: turn_id_header,
                stream: stream_turn,
                client_version: version_header,
                client_os: os_header,
            }),
        )
        .await;
    }

    if method == "POST"
        && let Some(session) = path.strip_prefix("/v1/client-view/")
    {
        return client_view::receive(&mut stream, ctx.store(), session, &body, &metrics).await;
    }

    if method == "POST"
        && let Some(session) = path.strip_prefix("/v1/feedback/invite/")
        && valid_session_id(session)
    {
        let invited = onboarding::claim_invitation(ctx.store(), session).unwrap_or(false);
        return respond(
            &mut stream,
            "200 OK",
            "application/json",
            if invited { b"true" } else { b"false" },
        )
        .await;
    }

    if let Some(rest) = path.strip_prefix("/v1/sessions/") {
        // Reserve marked turn requests before any desktop read or worker
        // routing. A malformed view must not claim the original /result or
        // fall through to an unfiltered progress response.
        if let Some((session, tail)) = rest.split_once("/turns/")
            && (viewer.mobile || tail.ends_with("/background"))
        {
            let Some(request) =
                continuity::phone::Request::parse(session, tail, method, &body, &viewer)
                    .filter(|_| turn_id_header.is_none())
            else {
                return respond(
                    &mut stream,
                    "404 Not Found",
                    "text/plain",
                    b"no phone route",
                )
                .await;
            };
            return request
                .handle(&mut stream, &ctx, &grant_provider, &token, &metrics)
                .await;
        }
        // Direct Cloud doesn't attach a native worker. Its live result and
        // inbox belong to the lease holder even if it runs an older binary.
        #[cfg(target_os = "linux")]
        if !viewer.local_only
            && !viewer.mobile
            && turn_id_header.is_none()
            && let Some(request) = continuity::phone::Direct::parse(rest, method, &body, &receipts)
            && request.relay(&mut stream, &ctx, &token, &metrics).await?
        {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        if method == "GET"
            && body.is_empty()
            && !viewer.local_only
            && let Some((session, tail)) = rest.split_once("/turns/")
            && let Some((turn, endpoint)) = tail.split_once('/')
            && worker::owner::route_read(
                &stream, &ctx, session, turn, endpoint, &receipts, &metrics,
            )
            .await
        {
            return Ok(());
        }
        if let Some(id) = rest.strip_suffix("/continuity") {
            return continuity::observe(
                &mut stream,
                &ctx,
                (&grant_provider, &token),
                method,
                id,
                viewer,
                &metrics,
            )
            .await;
        }
        if let Some((session_id, tail)) = rest.split_once("/turns/")
            && let Some(turn_id) = tail.strip_suffix("/result")
        {
            return turns::handle_result(
                &mut stream,
                &ctx,
                method,
                session_id,
                turn_id,
                receipts,
                &metrics,
            )
            .await;
        }
        if let Some((session_id, tail)) = rest.split_once("/turns/")
            && let Some(turn_id) = tail.strip_suffix("/progress")
        {
            return cancellation::handle_progress(
                &mut stream,
                &ctx,
                method,
                session_id,
                turn_id,
                receipts.probe(),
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
                (!viewer.local_only).then_some(token.as_str()),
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
            let offers = |name: &str| {
                capabilities_header
                    .as_deref()
                    .is_some_and(|caps| caps.split(',').any(|cap| cap.trim() == name))
            };
            if turn_id_header.is_some() && !body.is_empty() {
                return respond(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain",
                    b"unexpected worker body",
                )
                .await;
            }
            let inference_pin = (grant_provider == "worker" && client_env_header.is_some())
                .then(|| worker::inference_pin(capabilities_header.as_deref()))
                .flatten();
            let binding = worker::Binding {
                ctx,
                session: session_id.to_owned(),
                offer: worker::Offer {
                    provider: grant_provider,
                    workdir: workdir_header,
                    name: env_name_header,
                    client: client_env_header,
                    idle_close: offers(CAP_IDLE_CLOSE_V1),
                    capabilities: WorkerCapabilities {
                        inference_pin,
                        inference_link: inference_pin.map(|_| uuid::Uuid::new_v4()),
                        probe: offers(CAP_PROBE_ENV_V1),
                        bash_terminal: offers(CAP_BASH_TERMINAL_V1),
                        status: offers(CAP_ENV_STATUS_V1),
                    },
                },
                attach,
            };
            return worker::upgrade(stream, binding, turn_id_header.as_deref(), metrics).await;
        }
        if let Some((session_id, action)) = turn_route {
            let offered = migration.protocol.unwrap_or(1);
            migration.requires_tool_scope = action.starts_with("scoped-");
            let workspace_resume = matches!(action, "workspace-resume" | "scoped-workspace-resume");
            migration.workspace = offered >= 2
                && migration.enabled
                && turn_account.is_some()
                && capabilities_header.as_deref().is_some_and(|caps| {
                    check_capabilities(Some(caps), &[CAP_ENV_SANDBOX_V1, upgrade::WORKSPACE])
                        .is_ok()
                });
            if (workspace_resume && !migration.workspace)
                || (workspace_resume || matches!(action, "resume" | "scoped-resume"))
                    != migration.resume.is_some()
                || (migration.resume.is_some()
                    && (!migration.enabled
                        || turn_id_header.is_none()
                        || supersede_stale_turn.is_some()))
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
            let errors = turns::TurnErrorSink::new(&ctx, session_id, &metrics);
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
                .check_rate_limit(ctx.tenant_id().as_key(), max_rpm);
            if !allowed {
                return errors
                    .plain(
                        &mut stream,
                        "429 Too Many Requests",
                        "tenant rate limit exceeded",
                    )
                    .await;
            }
            // Unlike check_capabilities, a missing header never opts a legacy
            // client in. Only a dedicated resume with an independently verified
            // account matching the original lease can re-establish its scope.
            let sandbox_requested = (migration.resume.is_none() || workspace_resume)
                && capabilities_header.as_deref().is_some_and(|caps| {
                    caps.split(',').any(|cap| cap.trim() == CAP_ENV_SANDBOX_V1)
                });
            // The request is the sole owner. Cloned contexts and cached tools
            // carry only a Weak, including while awaiting admission or streaming.
            let owner = turn_account.map(Arc::new);
            let sandbox = match (sandbox_requested, owner.as_ref()) {
                (false, None) => None,
                (false, Some(_)) => {
                    return errors
                        .plain(&mut stream, "400 Bad Request", "unexpected authorization")
                        .await;
                }
                (true, None) => {
                    return errors
                        .plain(&mut stream, "401 Unauthorized", "account required")
                        .await;
                }
                (true, Some(account)) => {
                    let Some(verify) = handlers
                        .account_verifier
                        .filter(|_| handlers.turn_executor.is_some())
                    else {
                        return errors
                            .plain(&mut stream, "501 Not Implemented", "sandbox unavailable")
                            .await;
                    };
                    Some(turns::SandboxAuth {
                        account,
                        verify,
                        grant_provider: &grant_provider,
                    })
                }
            };
            migration.grant_expires = grant_expires;
            migration.expected_revision = viewer.revision;
            return handle_live_turn(
                &mut stream,
                &ctx,
                session_id,
                &body,
                turn_id_header.as_deref(),
                version_header.as_deref(),
                os_header,
                handlers.turn_admission,
                handlers.turn_executor,
                supersede_stale_turn.as_deref(),
                stream_turn,
                capabilities_header.as_deref().is_some_and(|caps| {
                    check_capabilities(Some(caps), &[CAP_TURN_RECOVERY_V1]).is_ok()
                }),
                receipts.include_usage(),
                migration,
                sandbox,
                metrics,
            )
            .await;
        }
        return session_file::handle(&mut stream, &ctx, method, rest, &body).await;
    }

    respond(&mut stream, "404 Not Found", "text/plain", b"not found").await
}

fn default_provider() -> String {
    "anthropic".to_string()
}

#[cfg(test)]
mod tests;
