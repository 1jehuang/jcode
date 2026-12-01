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
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

pub const WORKER_UPGRADE_PROTOCOL: &str = "jcode-exec-worker";
pub const WORKDIR_HEADER: &str = "x-jcode-workdir";
pub const ADMIN_TOKEN_HEADER: &str = "x-jcode-admin-token";
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_HEADER_LINES: usize = 64;
/// Maximum bytes accepted for the HTTP request line, including CRLF.
const MAX_REQUEST_LINE_BYTES: usize = 16 * 1024;
/// Maximum bytes accepted for a single HTTP header line, including CRLF.
const MAX_HEADER_LINE_BYTES: usize = 16 * 1024;
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_TURNS_PER_MINUTE: usize = 60;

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

pub const CAP_TURNS_V1: &str = "turns.v1";
pub const CAP_EXEC_WORKER_V1: &str = "exec_worker.v1";
pub const CAP_OUTPUT_CHUNK_V1: &str = "output_chunk.v1";
pub const CAP_PROBE_ENV_V1: &str = "probe_env.v1";
pub const CAP_RUN_HOOK_V1: &str = "run_hook.v1";

pub const SERVER_SUPPORTED_CAPABILITIES: &[&str] = &[
    CAP_TURNS_V1,
    CAP_EXEC_WORKER_V1,
    CAP_OUTPUT_CHUNK_V1,
    CAP_PROBE_ENV_V1,
    CAP_RUN_HOOK_V1,
];

/// Verify that a client advertising `X-Jcode-Capabilities` supports all
/// `required` capabilities. Clients that do not send the header are treated as
/// unspecified (legacy/curl) so basic tooling keeps working.
pub fn check_capabilities(header: Option<&str>, required: &[&str]) -> std::result::Result<(), Vec<String>> {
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

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct WorkerSnapshot {
    pub tenant_id: String,
    pub session_id: String,
    pub workdir: Option<String>,
    pub connected_at_unix_s: u64,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TurnSnapshot {
    pub tenant_id: String,
    pub session_id: String,
    pub provider: String,
    pub latency_ms: u64,
    pub ok: bool,
    pub status: String,
    pub at_unix_s: u64,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct MemoryProfile {
    pub gateway_rss_mb: u64,
    pub auth_proxy_rss_mb: u64,
    pub caddy_rss_mb: u64,
    pub session_data_kb: u64,
    pub other_rss_mb: u64,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct HostResources {
    pub cpu_pct: u8,
    pub mem_used_mb: u64,
    pub mem_total_mb: u64,
    pub disk_used_gb: f64,
    pub disk_total_gb: f64,
    pub load_1m: f64,
    #[serde(default)]
    pub memory_profile: Option<MemoryProfile>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ConnectedClientSnapshot {
    pub id: String,
    pub kind: String,
    pub tenant_id: String,
    pub session_id: String,
    pub detail: String,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TurnCheckpoint {
    pub tenant_id: String,
    pub session_id: String,
    pub prompt: String,
    pub provider: String,
    pub in_flight: bool,
    pub updated_at_unix_s: u64,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ReloadRequest {
    #[serde(default)]
    pub release_tag: Option<String>,
    #[serde(default)]
    pub download_url: Option<String>,
}

pub type ReloadHandler = Arc<
    dyn Fn(ReloadRequest) -> Pin<Box<dyn Future<Output = Result<String>> + Send>> + Send + Sync,
>;

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct VaultTenantSummary {
    pub tenant_id: String,
    pub providers: Vec<String>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct GatewayStatusSnapshot {
    pub ok: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub binary_updated_at_unix_s: Option<u64>,
    pub uptime_secs: u64,
    pub proxy_endpoint: String,
    pub storage_root: String,
    pub active_turns: usize,
    pub total_turns: u64,
    pub failed_turns: u64,
    pub auth_rejections: u64,
    pub total_worker_connections: u64,
    pub tenants_seen: usize,
    #[serde(default)]
    pub resumed_on_boot: usize,
    pub active_workers: Vec<WorkerSnapshot>,
    pub recent_turns: Vec<TurnSnapshot>,
    #[serde(default)]
    pub host: Option<HostResources>,
    #[serde(default)]
    pub connected_clients: Vec<ConnectedClientSnapshot>,
    #[serde(default)]
    pub vault: Vec<VaultTenantSummary>,
}

fn sample_runtime_socket_clients() -> Vec<ConnectedClientSnapshot> {
    let mut out = Vec::new();
    let Ok(output) = std::process::Command::new("ss").args(["-xp"]).output() else {
        return out;
    };
    if !output.status.success() {
        return out;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut idx = 0usize;
    for line in text.lines() {
        if line.contains("ESTAB") && line.contains("jcode-runtime-") {
            idx += 1;
            let sock = line
                .split_whitespace()
                .find(|tok| tok.contains("jcode-runtime-"))
                .unwrap_or("/tmp/jcode-runtime-1.sock");
            let peer_id = line
                .split_whitespace()
                .nth(5)
                .unwrap_or("-");
            out.push(ConnectedClientSnapshot {
                id: format!("client-{idx}"),
                kind: "tui-client".to_string(),
                tenant_id: "jeremy".to_string(),
                session_id: format!("sock:{peer_id}"),
                detail: sock.to_string(),
            });
        }
    }
    out
}

fn read_cpu_times() -> Option<(u64, u64)> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let line = stat.lines().next()?;
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse().ok())
        .collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
    let total: u64 = nums.iter().sum();
    Some((idle, total))
}

fn sample_memory_profile(storage_root: &std::path::Path, mem_used_mb: u64) -> MemoryProfile {
    let mut prof = MemoryProfile::default();

    if let Ok(out) = std::process::Command::new("ps")
        .args(["-eo", "comm=,rss="])
        .output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let Some(comm) = parts.next() else { continue };
            let rss_kb: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let rss_mb = rss_kb / 1024;
            if comm == "jcode" || comm.starts_with("jcode-serverles") {
                prof.gateway_rss_mb += rss_mb;
            } else if comm.starts_with("jcode-auth-prox") {
                prof.auth_proxy_rss_mb += rss_mb;
            } else if comm == "caddy" {
                prof.caddy_rss_mb += rss_mb;
            }
        }
    }

    // Sum persisted tenant session files under storage_root.
    let mut total_bytes = 0u64;
    if let Ok(tenants) = std::fs::read_dir(storage_root.join("tenants")) {
        for entry in tenants.flatten() {
            if let Ok(files) = std::fs::read_dir(entry.path().join("sessions")) {
                for f in files.flatten() {
                    if let Ok(meta) = f.metadata() {
                        total_bytes += meta.len();
                    }
                }
            }
        }
    }
    prof.session_data_kb = total_bytes / 1024;
    let accounted = prof.gateway_rss_mb + prof.auth_proxy_rss_mb + prof.caddy_rss_mb;
    prof.other_rss_mb = mem_used_mb.saturating_sub(accounted);
    prof
}

fn sample_host_resources(
    prev_cpu: &mut Option<(u64, u64)>,
    storage_root: &std::path::Path,
) -> HostResources {
    let mut res = HostResources::default();

    if let Some((idle, total)) = read_cpu_times() {
        if let Some((prev_idle, prev_total)) = *prev_cpu {
            let d_total = total.saturating_sub(prev_total);
            let d_idle = idle.saturating_sub(prev_idle);
            if d_total > 0 {
                let busy = d_total.saturating_sub(d_idle);
                res.cpu_pct = ((busy * 100) / d_total).min(100) as u8;
            }
        }
        *prev_cpu = Some((idle, total));
    }

    if let Ok(loadavg) = std::fs::read_to_string("/proc/loadavg")
        && let Some(first) = loadavg.split_whitespace().next()
    {
        res.load_1m = first.parse().unwrap_or(0.0);
    }

    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        let mut total_kb = 0u64;
        let mut avail_kb = 0u64;
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            }
        }
        res.mem_total_mb = total_kb / 1024;
        res.mem_used_mb = total_kb.saturating_sub(avail_kb) / 1024;
    }

    if let Ok(out) = std::process::Command::new("df")
        .args(["-k", "/"])
        .output()
        && out.status.success()
        && let Ok(text) = String::from_utf8(out.stdout)
        && let Some(line) = text.lines().nth(1)
    {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 4 {
            let total_kb: f64 = cols[1].parse().unwrap_or(0.0);
            let used_kb: f64 = cols[2].parse().unwrap_or(0.0);
            res.disk_total_gb = (total_kb / (1024.0 * 1024.0) * 10.0).round() / 10.0;
            res.disk_used_gb = (used_kb / (1024.0 * 1024.0) * 10.0).round() / 10.0;
        }
    }

    res.memory_profile = Some(sample_memory_profile(storage_root, res.mem_used_mb));
    res
}

struct GatewayMetrics {
    started_at: Instant,
    proxy_endpoint: String,
    storage_root: String,
    active_turns: usize,
    total_turns: u64,
    failed_turns: u64,
    auth_rejections: u64,
    total_worker_connections: u64,
    tenants_seen: HashSet<String>,
    resumed_on_boot: usize,
    active_workers: Vec<WorkerSnapshot>,
    recent_turns: VecDeque<TurnSnapshot>,
    tenant_turn_window: HashMap<String, VecDeque<Instant>>,
    prev_cpu: Option<(u64, u64)>,
}

impl GatewayMetrics {
    fn new(proxy_endpoint: String, storage_root: PathBuf) -> Self {
        Self {
            started_at: Instant::now(),
            proxy_endpoint,
            storage_root: storage_root.display().to_string(),
            active_turns: 0,
            total_turns: 0,
            failed_turns: 0,
            auth_rejections: 0,
            total_worker_connections: 0,
            tenants_seen: HashSet::new(),
            resumed_on_boot: 0,
            active_workers: Vec::new(),
            recent_turns: VecDeque::with_capacity(64),
            tenant_turn_window: HashMap::new(),
            prev_cpu: read_cpu_times(),
        }
    }

    /// Returns `true` if tenant is allowed to start a turn under the per-minute cap.
    fn check_rate_limit(&mut self, tenant_key: &str, max_per_min: usize) -> bool {
        let now = Instant::now();
        let cutoff = now.checked_sub(Duration::from_secs(60)).unwrap_or(now);
        let q = self
            .tenant_turn_window
            .entry(tenant_key.to_string())
            .or_default();
        while q.front().is_some_and(|t| *t < cutoff) {
            q.pop_front();
        }
        if q.len() >= max_per_min {
            return false;
        }
        q.push_back(now);
        true
    }

    fn snapshot(&mut self) -> GatewayStatusSnapshot {
        let host = sample_host_resources(
            &mut self.prev_cpu,
            std::path::Path::new(&self.storage_root),
        );
        let mut connected_clients = sample_runtime_socket_clients();
        for w in &self.active_workers {
            connected_clients.push(ConnectedClientSnapshot {
                id: format!("worker:{}", w.session_id),
                kind: "exec-worker".to_string(),
                tenant_id: w.tenant_id.clone(),
                session_id: w.session_id.clone(),
                detail: w.workdir.clone().unwrap_or_else(|| "-".to_string()),
            });
        }
        let version = std::env::var("JCODE_RUNTIME_VERSION")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("v{}", env!("CARGO_PKG_VERSION")));
        let binary_updated_at_unix_s = std::env::current_exe()
            .ok()
            .and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        GatewayStatusSnapshot {
            ok: true,
            version,
            binary_updated_at_unix_s,
            uptime_secs: self.started_at.elapsed().as_secs(),
            proxy_endpoint: self.proxy_endpoint.clone(),
            storage_root: self.storage_root.clone(),
            active_turns: self.active_turns,
            total_turns: self.total_turns,
            failed_turns: self.failed_turns,
            auth_rejections: self.auth_rejections,
            total_worker_connections: self.total_worker_connections,
            tenants_seen: self.tenants_seen.len(),
            resumed_on_boot: self.resumed_on_boot,
            active_workers: self.active_workers.clone(),
            recent_turns: self.recent_turns.iter().cloned().collect(),
            host: Some(host),
            connected_clients,
            vault: Vec::new(),
        }
    }
}

fn now_unix_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TurnRequest {
    pub prompt: String,
    #[serde(default = "default_provider")]
    pub provider: String,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TurnResult {
    pub response: String,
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
        ) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

pub type AccountVerifier = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<TenantId>> + Send>> + Send + Sync,
>;

#[derive(Debug, Clone, serde::Deserialize)]
pub struct AuthExchangeRequest {
    pub account_token: String,
    #[serde(default = "default_provider")]
    pub provider: String,
    /// Optional BYOK provider credentials imported from the user's local/cloud auth
    /// into the out-of-process AuthProxy vault. Never persisted in the gateway.
    #[serde(default)]
    pub credentials: HashMap<String, String>,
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
        handlers: GatewayHandlers,
    ) -> Result<Self> {
        let listener = TcpListener::bind(bind_addr).await?;
        let addr = listener.local_addr()?;
        let recovered = scan_inflight_checkpoints(&storage_root);
        let mut initial_metrics = GatewayMetrics::new(
            proxy_endpoint.clone(),
            storage_root.clone(),
        );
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
            tokio::spawn(async move {
                for cp in recovered {
                    let Ok(tid) = TenantId::remote(&cp.tenant_id) else {
                        continue;
                    };
                    let grant = signer_bg.issue(&tid, &cp.provider, 300);
                    let Ok(ctx) = TenantContext::remote(
                        tid,
                        &storage_root_bg,
                        proxy_endpoint_bg.clone(),
                        grant,
                    ) else {
                        continue;
                    };
                    let req = TurnRequest {
                        prompt: cp.prompt.clone(),
                        provider: cp.provider.clone(),
                    };
                    if let Ok(result) = executor(ctx.clone(), cp.session_id.clone(), req).await {
                        let rel = format!("sessions/{}.json", cp.session_id);
                        let mut transcript: StoredTranscript = ctx
                            .store
                            .read_scoped(&rel)
                            .ok()
                            .and_then(|b| serde_json::from_slice(&b).ok())
                            .unwrap_or_default();
                        transcript.turns.push(StoredTurn {
                            prompt: cp.prompt.clone(),
                            response: result.response,
                        });
                        if let Ok(bytes) = serde_json::to_vec(&transcript) {
                            let _ = ctx.store.write_scoped(&rel, &bytes);
                        }
                    }
                    let cp_rel = format!("sessions/{}.checkpoint.json", cp.session_id);
                    let cleared = TurnCheckpoint {
                        in_flight: false,
                        updated_at_unix_s: now_unix_s(),
                        ..cp
                    };
                    if let Ok(bytes) = serde_json::to_vec(&cleared) {
                        let _ = ctx.store.write_scoped(&cp_rel, &bytes);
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
                    let _ = handle_request(
                        stream,
                        storage_root,
                        proxy_endpoint,
                        signer,
                        handlers,
                        metrics,
                    )
                    .await;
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

async fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    Ok(())
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

enum BoundedLine {
    Eof,
    Line(String),
    TooLong,
}

/// Read a single line while capping how many bytes the client can make us
/// buffer. `read_line` keeps appending until it sees a newline, so a client
/// that never sends one can hold an unbounded amount of memory per connection
/// until the read timeout fires.
async fn read_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<BoundedLine> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            break;
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let take = newline.map_or(available.len(), |pos| pos + 1);
        if buf.len().saturating_add(take) > max_bytes {
            return Ok(BoundedLine::TooLong);
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline.is_some() {
            break;
        }
    }
    let line = String::from_utf8(buf).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "request contains invalid UTF-8",
        )
    })?;
    Ok(BoundedLine::Line(line))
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
    let request_line = match tokio::time::timeout(
        REQUEST_READ_TIMEOUT,
        read_line_bounded(&mut reader, MAX_REQUEST_LINE_BYTES),
    )
    .await
    {
        Ok(Ok(BoundedLine::Line(line))) => line,
        Ok(Ok(BoundedLine::Eof)) => return Ok(()),
        Ok(Ok(BoundedLine::TooLong)) => {
            drop(reader);
            return respond(
                &mut stream,
                "431 Request Header Fields Too Large",
                "text/plain",
                b"request line too long",
            )
            .await;
        }
        _ => return Ok(()),
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");

    let mut grant_token: Option<String> = None;
    let mut admin_token_hdr: Option<String> = None;
    let mut upgrade_proto: Option<String> = None;
    let mut workdir_header: Option<String> = None;
    let mut capabilities_header: Option<String> = None;
    let mut content_length: usize = 0;
    let mut header_count: usize = 0;
    loop {
        let line = match tokio::time::timeout(
            REQUEST_READ_TIMEOUT,
            read_line_bounded(&mut reader, MAX_HEADER_LINE_BYTES),
        )
        .await
        {
            Ok(Ok(BoundedLine::Line(line))) => line,
            Ok(Ok(BoundedLine::Eof)) => break,
            Ok(Ok(BoundedLine::TooLong)) => {
                drop(reader);
                return respond(
                    &mut stream,
                    "431 Request Header Fields Too Large",
                    "text/plain",
                    b"header line too long",
                )
                .await;
            }
            _ => {
                drop(reader);
                return respond(
                    &mut stream,
                    "408 Request Timeout",
                    "text/plain",
                    b"request timeout",
                )
                .await;
            }
        };
        if line == "\r\n" || line == "\n" {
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
            } else if key == WORKDIR_HEADER {
                workdir_header = Some(val.to_string());
            } else if key == CAPABILITIES_HEADER {
                capabilities_header = Some(val.to_string());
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
            b"payload exceeds 1 MiB limit",
        )
        .await;
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let Ok(Ok(_)) =
            tokio::time::timeout(REQUEST_READ_TIMEOUT, reader.read_exact(&mut body)).await
        else {
            drop(reader);
            return respond(&mut stream, "408 Request Timeout", "text/plain", b"body read timeout").await;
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
        let mut snap = metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot();
        let proxy_addr = proxy_endpoint
            .strip_prefix("http://")
            .unwrap_or(proxy_endpoint.as_str());
        if let Ok(Ok(mut proxy_sock)) = tokio::time::timeout(
            Duration::from_millis(500),
            TcpStream::connect(proxy_addr),
        )
        .await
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
                    && let Ok(tenants) =
                        serde_json::from_value::<Vec<VaultTenantSummary>>(v["tenants"].clone())
                {
                    snap.vault = tenants;
                }
            }
        }
        let json = serde_json::to_vec(&snap)?;
        return respond(&mut stream, "200 OK", "application/json", &json).await;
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
                return respond(&mut stream, "400 Bad Request", "text/plain", b"invalid reload json").await;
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
                return respond(&mut stream, "202 Accepted", "application/json", out.as_bytes()).await;
            }
            Err(err) => {
                let msg = format!("reload failed: {err}");
                return respond(&mut stream, "500 Internal Server Error", "text/plain", msg.as_bytes()).await;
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
            return respond(&mut stream, "400 Bad Request", "text/plain", b"invalid exchange json").await;
        };
        let Ok(tenant_id) = verifier(req.account_token).await else {
            metrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .auth_rejections += 1;
            return respond(&mut stream, "401 Unauthorized", "text/plain", b"invalid account token").await;
        };
        const GRANT_TTL_SECS: u64 = 3600;
        let grant = signer.issue(&tenant_id, &req.provider, GRANT_TTL_SECS);
        let mut imported_providers = 0usize;
        let mut stored_providers: Vec<String> = Vec::new();
        let proxy_addr = proxy_endpoint
            .strip_prefix("http://")
            .unwrap_or(proxy_endpoint.as_str());
        if !req.credentials.is_empty() {
            let Ok(mut proxy_sock) = TcpStream::connect(proxy_addr).await else {
                return respond(&mut stream, "502 Bad Gateway", "text/plain", b"auth proxy unreachable").await;
            };
            let cred_json = serde_json::to_string(&req.credentials)?;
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
                return respond(&mut stream, "502 Bad Gateway", "text/plain", b"vault import failed").await;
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
        return respond(&mut stream, "401 Unauthorized", "text/plain", b"missing tenant grant").await;
    };
    let Ok((tenant_key, _provider)) = signer.verify(&token) else {
        metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .auth_rejections += 1;
        return respond(&mut stream, "403 Forbidden", "text/plain", b"invalid tenant grant").await;
    };
    let Ok(tenant_id) = TenantId::remote(tenant_key) else {
        return respond(&mut stream, "403 Forbidden", "text/plain", b"invalid tenant id").await;
    };
    metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .tenants_seen
        .insert(tenant_id.as_key().to_string());
    let Ok(ctx) = TenantContext::remote(
        tenant_id,
        &storage_root,
        proxy_endpoint,
        SecretString::new(token),
    ) else {
        return respond(&mut stream, "500 Internal Server Error", "text/plain", b"store error").await;
    };

    if let Some(rest) = path.strip_prefix("/v1/sessions/") {
        if let Some(session_id) = rest.strip_suffix("/worker") {
            if method != "POST" {
                return respond(&mut stream, "405 Method Not Allowed", "text/plain", b"method not allowed").await;
            }
            if !valid_session_id(session_id) {
                return respond(&mut stream, "400 Bad Request", "text/plain", b"invalid session id").await;
            }
            if let Err(missing) = check_capabilities(capabilities_header.as_deref(), &[CAP_EXEC_WORKER_V1]) {
                let err_body = serde_json::json!({
                    "error": "missing_capabilities",
                    "missing": missing,
                    "required": [CAP_EXEC_WORKER_V1],
                })
                .to_string();
                return respond(&mut stream, "426 Upgrade Required", "application/json", err_body.as_bytes()).await;
            }
            if upgrade_proto.as_deref() != Some(WORKER_UPGRADE_PROTOCOL) {
                return respond(&mut stream, "426 Upgrade Required", "text/plain", b"expected Upgrade: jcode-exec-worker").await;
            }
            let Some(attach) = handlers.worker_attach else {
                return respond(&mut stream, "501 Not Implemented", "text/plain", b"worker attach handler not configured").await;
            };
            let switch_resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: {WORKER_UPGRADE_PROTOCOL}\r\nConnection: Upgrade\r\n\r\n"
            );
            stream.write_all(switch_resp.as_bytes()).await?;
            stream.flush().await?;
            {
                let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
                m.total_worker_connections += 1;
                m.active_workers.retain(|w| {
                    !(w.tenant_id == ctx.tenant_id.as_key() && w.session_id == session_id)
                });
                m.active_workers.push(WorkerSnapshot {
                    tenant_id: ctx.tenant_id.as_key().to_string(),
                    session_id: session_id.to_string(),
                    workdir: workdir_header.clone(),
                    connected_at_unix_s: now_unix_s(),
                });
            }
            attach(ctx, session_id.to_string(), stream, workdir_header).await;
            return Ok(());
        }
        if let Some(session_id) = rest.strip_suffix("/turn") {
            if method != "POST" {
                return respond(&mut stream, "405 Method Not Allowed", "text/plain", b"method not allowed").await;
            }
            if !valid_session_id(session_id) {
                return respond(&mut stream, "400 Bad Request", "text/plain", b"invalid session id").await;
            }
            if let Err(missing) = check_capabilities(capabilities_header.as_deref(), &[CAP_TURNS_V1]) {
                let err_body = serde_json::json!({
                    "error": "missing_capabilities",
                    "missing": missing,
                    "required": [CAP_TURNS_V1],
                })
                .to_string();
                return respond(&mut stream, "426 Upgrade Required", "application/json", err_body.as_bytes()).await;
            }
            let max_rpm = handlers.max_turns_per_minute.unwrap_or(MAX_TURNS_PER_MINUTE);
            let allowed = metrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .check_rate_limit(ctx.tenant_id.as_key(), max_rpm);
            if !allowed {
                return respond(
                    &mut stream,
                    "429 Too Many Requests",
                    "text/plain",
                    b"tenant rate limit exceeded",
                )
                .await;
            }
            return handle_live_turn(
                &mut stream,
                &ctx,
                session_id,
                &body,
                handlers.turn_executor,
                metrics,
            )
            .await;
        }
        let session_id = rest;
        if !valid_session_id(session_id) {
            return respond(&mut stream, "400 Bad Request", "text/plain", b"invalid session id").await;
        }
        let rel = format!("sessions/{session_id}.json");
        match method {
            "PUT" => match ctx.store.write_scoped(&rel, &body) {
                Ok(_) => return respond(&mut stream, "200 OK", "application/json", br#"{"saved":true}"#).await,
                Err(_) => return respond(&mut stream, "500 Internal Server Error", "text/plain", b"write failed").await,
            },
            "GET" => match ctx.store.read_scoped(&rel) {
                Ok(data) => return respond(&mut stream, "200 OK", "application/json", &data).await,
                Err(_) => return respond(&mut stream, "404 Not Found", "text/plain", b"not found").await,
            },
            _ => return respond(&mut stream, "405 Method Not Allowed", "text/plain", b"method not allowed").await,
        }
    }

    respond(&mut stream, "404 Not Found", "text/plain", b"not found").await
}

fn default_provider() -> String {
    "anthropic".to_string()
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct StoredTranscript {
    turns: Vec<StoredTurn>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredTurn {
    prompt: String,
    response: String,
}

async fn handle_live_turn(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    session_id: &str,
    body: &[u8],
    turn_executor: Option<TurnExecutor>,
    metrics: Arc<StdMutex<GatewayMetrics>>,
) -> Result<()> {
    let Ok(req) = serde_json::from_slice::<TurnRequest>(body) else {
        return respond(stream, "400 Bad Request", "text/plain", b"invalid turn json").await;
    };

    let started = Instant::now();
    {
        let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
        m.active_turns += 1;
        m.total_turns += 1;
    }

    // Persist an in-flight checkpoint before executing so a binary reload or
    // crash can auto-resume this turn on startup (matching local Jcode reload).
    let cp_rel = format!("sessions/{session_id}.checkpoint.json");
    let inflight_cp = TurnCheckpoint {
        tenant_id: ctx.tenant_id.as_key().to_string(),
        session_id: session_id.to_string(),
        prompt: req.prompt.clone(),
        provider: req.provider.clone(),
        in_flight: true,
        updated_at_unix_s: now_unix_s(),
    };
    if let Ok(cp_bytes) = serde_json::to_vec(&inflight_cp) {
        let _ = ctx.store.write_scoped(&cp_rel, &cp_bytes);
    }

    let outcome: std::result::Result<String, (String, String)> = if let Some(executor) = turn_executor {
        match executor(ctx.clone(), session_id.to_string(), req.clone()).await {
            Ok(result) => Ok(result.response),
            Err(err) => Err(("502 Bad Gateway".to_string(), format!("turn execution failed: {err}"))),
        }
    } else {
        match &ctx.transport {
            crate::CredentialTransport::AuthProxy { endpoint, grant } => {
                let proxy_addr = endpoint
                    .strip_prefix("http://")
                    .unwrap_or(endpoint.as_str());
                match TcpStream::connect(proxy_addr).await {
                    Err(_) => Err(("502 Bad Gateway".to_string(), "auth proxy unreachable".to_string())),
                    Ok(mut proxy_sock) => {
                        let upstream_body = serde_json::json!({ "prompt": req.prompt }).to_string();
                        let http_req = format!(
                            "POST /v1/messages HTTP/1.1\r\nHost: {proxy_addr}\r\n{}: {}\r\n{}: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            GRANT_HEADER,
                            grant.expose(),
                            crate::auth_proxy::PROVIDER_HEADER,
                            req.provider,
                            upstream_body.len(),
                            upstream_body
                        );
                        proxy_sock.write_all(http_req.as_bytes()).await?;
                        proxy_sock.flush().await?;
                        let mut raw_resp = String::new();
                        proxy_sock.read_to_string(&mut raw_resp).await?;

                        let (head, resp_body) = raw_resp
                            .split_once("\r\n\r\n")
                            .unwrap_or((raw_resp.as_str(), ""));
                        if !head.starts_with("HTTP/1.1 200") {
                            Err(("502 Bad Gateway".to_string(), resp_body.to_string()))
                        } else {
                            Ok(resp_body.to_string())
                        }
                    }
                }
            }
            _ => Err((
                "500 Internal Server Error".to_string(),
                "missing auth proxy transport".to_string(),
            )),
        }
    };

    let latency_ms = started.elapsed().as_millis() as u64;
    let resp_body = match outcome {
        Ok(body) => {
            let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
            m.active_turns = m.active_turns.saturating_sub(1);
            if m.recent_turns.len() >= 50 {
                m.recent_turns.pop_front();
            }
            m.recent_turns.push_back(TurnSnapshot {
                tenant_id: ctx.tenant_id.as_key().to_string(),
                session_id: session_id.to_string(),
                provider: req.provider.clone(),
                latency_ms,
                ok: true,
                status: "200 OK".to_string(),
                at_unix_s: now_unix_s(),
            });
            body
        }
        Err((status, msg)) => {
            {
                let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
                m.active_turns = m.active_turns.saturating_sub(1);
                m.failed_turns += 1;
                if m.recent_turns.len() >= 50 {
                    m.recent_turns.pop_front();
                }
                m.recent_turns.push_back(TurnSnapshot {
                    tenant_id: ctx.tenant_id.as_key().to_string(),
                    session_id: session_id.to_string(),
                    provider: req.provider.clone(),
                    latency_ms,
                    ok: false,
                    status: status.clone(),
                    at_unix_s: now_unix_s(),
                });
            }
            return respond(stream, &status, "text/plain", msg.as_bytes()).await;
        }
    };

    let rel = format!("sessions/{session_id}.json");
    let mut transcript: StoredTranscript = ctx
        .store
        .read_scoped(&rel)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    transcript.turns.push(StoredTurn {
        prompt: req.prompt,
        response: resp_body.clone(),
    });
    let serialized = serde_json::to_vec(&transcript)?;
    ctx.store.write_scoped(&rel, &serialized)?;

    // Mark checkpoint completed now that the turn result is durably stored.
    let done_cp = TurnCheckpoint {
        in_flight: false,
        updated_at_unix_s: now_unix_s(),
        ..inflight_cp
    };
    if let Ok(cp_bytes) = serde_json::to_vec(&done_cp) {
        let _ = ctx.store.write_scoped(&cp_rel, &cp_bytes);
    }

    let out = serde_json::json!({
        "session_id": session_id,
        "tenant_id": ctx.tenant_id.as_key(),
        "response": resp_body,
        "turn_count": transcript.turns.len(),
    })
    .to_string();
    respond(stream, "200 OK", "application/json", out.as_bytes()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn http_call(addr: SocketAddr, method: &str, path: &str, grant: Option<&str>, body: &str) -> String {
        let mut sock = TcpStream::connect(addr).await.unwrap();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
        if let Some(g) = grant {
            req.push_str(&format!("{GRANT_HEADER}: {g}\r\n"));
        }
        req.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ));
        sock.write_all(req.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();
        resp
    }

    #[tokio::test]
    async fn gateway_isolates_tenant_sessions_and_rejects_unauthenticated() {
        let dir = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("gateway-test-key"));
        let gw = ServerlessGateway::start(
            "127.0.0.1:0".parse().unwrap(),
            dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer.clone(),
        )
        .await
        .unwrap();

        let health = http_call(gw.addr(), "GET", "/health", None, "").await;
        assert!(health.contains("200 OK") && health.contains(r#""ok":true"#), "{health}");
        assert!(health.contains(CAP_EXEC_WORKER_V1) && health.contains(CAP_TURNS_V1), "{health}");

        // Self-dev / custom client missing a required capability gets 426 with exact missing list.
        let grant_cap = signer.issue(&TenantId::remote("tenant-cap").unwrap(), "anthropic", 60);
        let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
        let req = format!(
            "POST /v1/sessions/s1/turn HTTP/1.1\r\nHost: localhost\r\n{GRANT_HEADER}: {}\r\n{CAPABILITIES_HEADER}: probe_env.v1\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            grant_cap.expose()
        );
        sock.write_all(req.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let mut cap_resp = String::new();
        sock.read_to_string(&mut cap_resp).await.unwrap();
        assert!(
            cap_resp.contains("426 Upgrade Required") && cap_resp.contains(CAP_TURNS_V1),
            "{cap_resp}"
        );

        let unauth = http_call(gw.addr(), "GET", "/v1/sessions/s1", None, "").await;
        assert!(unauth.contains("401 Unauthorized"), "{unauth}");

        let grant_a = signer.issue(&TenantId::remote("tenant-a").unwrap(), "gateway", 60);
        let grant_b = signer.issue(&TenantId::remote("tenant-b").unwrap(), "gateway", 60);

        let put_a = http_call(gw.addr(), "PUT", "/v1/sessions/s1", Some(grant_a.expose()), r#"{"secret":"A"}"#).await;
        assert!(put_a.contains("200 OK"), "{put_a}");

        // Tenant A sees its own session; Tenant B gets 404 for the same session ID.
        let get_a = http_call(gw.addr(), "GET", "/v1/sessions/s1", Some(grant_a.expose()), "").await;
        assert!(get_a.contains("200 OK") && get_a.contains(r#"{"secret":"A"}"#), "{get_a}");

        let get_b = http_call(gw.addr(), "GET", "/v1/sessions/s1", Some(grant_b.expose()), "").await;
        assert!(get_b.contains("404 Not Found") && !get_b.contains(r#"{"secret":"A"}"#), "{get_b}");
    }

    #[tokio::test]
    async fn gateway_executes_live_turns_through_auth_proxy_with_zero_cross_tenant_leakage() {
        use crate::auth_proxy::{AuthProxyServer, TenantSecretVault};

        // 1. Mock upstream LLM server returning the Authorization header + prompt it saw.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let _upstream = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut sock);
                    let mut auth = String::new();
                    let mut cl = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0
                            || line == "\r\n"
                            || line == "\n"
                        {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("authorization") {
                                auth = v.trim().to_string();
                            } else if k.trim().eq_ignore_ascii_case("content-length") {
                                cl = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    let mut body = vec![0u8; cl];
                    if cl > 0 {
                        let _ = reader.read_exact(&mut body).await;
                    }
                    drop(reader);
                    let reply = format!("upstream_auth={auth}|body={}", String::from_utf8_lossy(&body));
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.flush().await;
                });
            }
        });

        // 2. AuthProxy holds tenant secrets; ServerlessGateway holds ZERO secrets.
        let signer = TenantGrantSigner::new(SecretString::new("e2e-signing-key"));
        let vault = TenantSecretVault::new();
        let tenant_a = TenantId::remote("tenant-a").unwrap();
        let tenant_b = TenantId::remote("tenant-b").unwrap();
        vault.insert(&tenant_a, "anthropic", SecretString::new("LIVE_KEY_A"));
        vault.insert(&tenant_b, "anthropic", SecretString::new("LIVE_KEY_B"));

        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer.clone(),
            vault,
        )
        .await
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let gw = ServerlessGateway::start(
            "127.0.0.1:0".parse().unwrap(),
            dir.path().to_path_buf(),
            format!("http://{}", proxy.addr()),
            signer.clone(),
        )
        .await
        .unwrap();

        let grant_a = signer.issue(&tenant_a, "anthropic", 60);
        let grant_b = signer.issue(&tenant_b, "anthropic", 60);

        // 3. Fire concurrent live turns for Tenant A and Tenant B on the same session ID.
        let (turn_a, turn_b) = tokio::join!(
            http_call(
                gw.addr(),
                "POST",
                "/v1/sessions/s1/turn",
                Some(grant_a.expose()),
                r#"{"prompt":"hello from A","provider":"anthropic"}"#,
            ),
            http_call(
                gw.addr(),
                "POST",
                "/v1/sessions/s1/turn",
                Some(grant_b.expose()),
                r#"{"prompt":"hello from B","provider":"anthropic"}"#,
            ),
        );

        assert!(turn_a.contains("200 OK") && turn_a.contains("Bearer LIVE_KEY_A"), "{turn_a}");
        assert!(!turn_a.contains("LIVE_KEY_B") && !turn_a.contains("hello from B"), "{turn_a}");

        assert!(turn_b.contains("200 OK") && turn_b.contains("Bearer LIVE_KEY_B"), "{turn_b}");
        assert!(!turn_b.contains("LIVE_KEY_A") && !turn_b.contains("hello from A"), "{turn_b}");

        // 4. Verify persisted transcripts in TenantStore are strictly isolated.
        let saved_a = http_call(gw.addr(), "GET", "/v1/sessions/s1", Some(grant_a.expose()), "").await;
        assert!(saved_a.contains("hello from A") && !saved_a.contains("hello from B"), "{saved_a}");

        let saved_b = http_call(gw.addr(), "GET", "/v1/sessions/s1", Some(grant_b.expose()), "").await;
        assert!(saved_b.contains("hello from B") && !saved_b.contains("hello from A"), "{saved_b}");
    }

    #[tokio::test]
    async fn gateway_enforces_admin_token_body_limit_and_rate_limit() {
        let dir = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("sec-test-key"));
        let exec: TurnExecutor = Arc::new(|_ctx, _sid, _req| {
            Box::pin(async {
                Ok(TurnResult {
                    response: "ok".to_string(),
                })
            })
        });
        let gw = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse().unwrap(),
            dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer.clone(),
            GatewayHandlers {
                turn_executor: Some(exec),
                worker_attach: None,
                account_verifier: None,
                reload_handler: None,
                admin_token: Some(SecretString::new("super-secret-admin")),
                max_turns_per_minute: Some(2),
            },
        )
        .await
        .unwrap();

        // 1. /v1/admin/status rejects missing or wrong token, accepts valid token.
        let no_tok = http_call(gw.addr(), "GET", "/v1/admin/status", None, "").await;
        assert!(no_tok.contains("401 Unauthorized"), "{no_tok}");

        let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
        let bad_req = format!(
            "GET /v1/admin/status HTTP/1.1\r\nHost: localhost\r\n{ADMIN_TOKEN_HEADER}: wrong\r\nConnection: close\r\n\r\n"
        );
        sock.write_all(bad_req.as_bytes()).await.unwrap();
        let mut bad_resp = String::new();
        sock.read_to_string(&mut bad_resp).await.unwrap();
        assert!(bad_resp.contains("403 Forbidden"), "{bad_resp}");

        let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
        let ok_req = format!(
            "GET /v1/admin/status HTTP/1.1\r\nHost: localhost\r\n{ADMIN_TOKEN_HEADER}: super-secret-admin\r\nConnection: close\r\n\r\n"
        );
        sock.write_all(ok_req.as_bytes()).await.unwrap();
        let mut ok_resp = String::new();
        sock.read_to_string(&mut ok_resp).await.unwrap();
        assert!(ok_resp.contains("200 OK") && ok_resp.contains(r#""ok":true"#), "{ok_resp}");

        // 2. Oversized Content-Length rejected with 413 before allocation.
        let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
        let big_req = format!(
            "POST /v1/sessions/s1/turn HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        sock.write_all(big_req.as_bytes()).await.unwrap();
        let mut big_resp = String::new();
        sock.read_to_string(&mut big_resp).await.unwrap();
        assert!(big_resp.contains("413 Payload Too Large"), "{big_resp}");

        // 3. Per-tenant rate limit (2/min) blocks 3rd turn with 429.
        let grant = signer.issue(&TenantId::remote("rate-tenant").unwrap(), "anthropic", 60);
        let r1 = http_call(gw.addr(), "POST", "/v1/sessions/s1/turn", Some(grant.expose()), r#"{"prompt":"1"}"#).await;
        let r2 = http_call(gw.addr(), "POST", "/v1/sessions/s1/turn", Some(grant.expose()), r#"{"prompt":"2"}"#).await;
        let r3 = http_call(gw.addr(), "POST", "/v1/sessions/s1/turn", Some(grant.expose()), r#"{"prompt":"3"}"#).await;
        assert!(r1.contains("200 OK"), "{r1}");
        assert!(r2.contains("200 OK"), "{r2}");
        assert!(r3.contains("429 Too Many Requests"), "{r3}");
    }

    async fn start_line_limit_gateway() -> (ServerlessGateway, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("line-limit-test-key"));
        let gw = ServerlessGateway::start(
            "127.0.0.1:0".parse().unwrap(),
            dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer,
        )
        .await
        .unwrap();
        (gw, dir)
    }

    /// Write a raw request while concurrently reading the response. Rejected
    /// requests can make the server close the connection before the client has
    /// finished writing, so write errors are expected and ignored.
    async fn raw_http_call(addr: SocketAddr, request: &[u8]) -> String {
        let sock = TcpStream::connect(addr).await.unwrap();
        let (mut read_half, mut write_half) = sock.into_split();
        let request = request.to_vec();
        let write = async move {
            let _ = write_half.write_all(&request).await;
            let _ = write_half.shutdown().await;
        };
        let read = async move {
            let mut resp = String::new();
            let _ = read_half.read_to_string(&mut resp).await;
            resp
        };
        let (_, resp) = tokio::join!(write, read);
        resp
    }

    #[tokio::test]
    async fn gateway_accepts_requests_within_line_limits() {
        let (gw, _dir) = start_line_limit_gateway().await;
        let pad_len = MAX_HEADER_LINE_BYTES - "X-Pad: ".len() - "\r\n".len();
        let req = format!(
            "GET /health HTTP/1.1\r\nHost: localhost\r\nX-Pad: {}\r\nConnection: close\r\n\r\n",
            "A".repeat(pad_len)
        );
        let resp = raw_http_call(gw.addr(), req.as_bytes()).await;
        assert!(resp.contains("200 OK"), "{resp}");
    }

    #[tokio::test]
    async fn gateway_rejects_oversized_request_line_with_431() {
        let (gw, _dir) = start_line_limit_gateway().await;
        let req = format!(
            "GET /{} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            "A".repeat(MAX_REQUEST_LINE_BYTES)
        );
        let resp = raw_http_call(gw.addr(), req.as_bytes()).await;
        assert!(
            resp.contains("431 Request Header Fields Too Large"),
            "{resp}"
        );
    }

    #[tokio::test]
    async fn gateway_rejects_oversized_header_line_with_431() {
        let (gw, _dir) = start_line_limit_gateway().await;
        let req = format!(
            "GET /health HTTP/1.1\r\nHost: localhost\r\nX-Pad: {}\r\nConnection: close\r\n\r\n",
            "A".repeat(MAX_HEADER_LINE_BYTES)
        );
        let resp = raw_http_call(gw.addr(), req.as_bytes()).await;
        assert!(
            resp.contains("431 Request Header Fields Too Large"),
            "{resp}"
        );
    }

    /// Send a request whose final line is never terminated and keep the write
    /// half open. Only a bounded reader can answer before
    /// `REQUEST_READ_TIMEOUT`; a `read_line` followed by a length check would
    /// wait for a newline or EOF while buffering the whole line.
    async fn raw_http_call_unterminated(addr: SocketAddr, request: &[u8]) -> String {
        let sock = TcpStream::connect(addr).await.unwrap();
        let (mut read_half, mut write_half) = sock.into_split();
        let request = request.to_vec();
        let write = async move {
            let _ = write_half.write_all(&request).await;
            let _ = write_half.flush().await;
            write_half
        };
        let read = async move {
            let mut resp = String::new();
            tokio::time::timeout(Duration::from_secs(5), read_half.read_to_string(&mut resp))
                .await
                .expect(
                    "gateway must reject an oversized unterminated line before the read timeout",
                )
                .unwrap();
            resp
        };
        let (_write_half, resp) = tokio::join!(write, read);
        resp
    }

    #[tokio::test]
    async fn gateway_rejects_unterminated_oversized_lines_before_timeout() {
        let (gw, _dir) = start_line_limit_gateway().await;

        let req = format!("GET /{}", "A".repeat(MAX_REQUEST_LINE_BYTES));
        let resp = raw_http_call_unterminated(gw.addr(), req.as_bytes()).await;
        assert!(
            resp.contains("431 Request Header Fields Too Large")
                && resp.contains("request line too long"),
            "{resp}"
        );

        let req = format!(
            "GET /health HTTP/1.1\r\nHost: localhost\r\nX-Pad: {}",
            "A".repeat(MAX_HEADER_LINE_BYTES)
        );
        let resp = raw_http_call_unterminated(gw.addr(), req.as_bytes()).await;
        assert!(
            resp.contains("431 Request Header Fields Too Large")
                && resp.contains("header line too long"),
            "{resp}"
        );
    }

    #[tokio::test]
    async fn jcode_account_exchange_imports_byok_credentials_into_auth_proxy_and_runs_turn() {
        use crate::auth_proxy::{AuthProxyServer, TenantSecretVault};

        // 1. Mock upstream LLM server echoing the Authorization header it received.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let _upstream = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut sock);
                    let mut auth = String::new();
                    let mut cl = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0
                            || line == "\r\n"
                            || line == "\n"
                        {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("authorization") {
                                auth = v.trim().to_string();
                            } else if k.trim().eq_ignore_ascii_case("content-length") {
                                cl = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    let mut body = vec![0u8; cl];
                    if cl > 0 {
                        let _ = reader.read_exact(&mut body).await;
                    }
                    drop(reader);
                    let reply = format!("byok_auth={auth}");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.flush().await;
                });
            }
        });

        let signer = TenantGrantSigner::new(SecretString::new("byok-exchange-key"));
        let vault = TenantSecretVault::new();
        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer.clone(),
            vault,
        )
        .await
        .unwrap();

        let verifier: AccountVerifier = Arc::new(|tok| {
            Box::pin(async move {
                if tok == "jcode-acct-alice" {
                    TenantId::remote("user-alice")
                } else {
                    anyhow::bail!("unknown account token")
                }
            })
        });

        let dir = tempfile::tempdir().unwrap();
        let gw = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse().unwrap(),
            dir.path().to_path_buf(),
            format!("http://{}", proxy.addr()),
            signer,
            GatewayHandlers {
                account_verifier: Some(verifier),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Invalid Jcode account token rejected with 401.
        let bad = http_call(
            gw.addr(),
            "POST",
            "/v1/auth/exchange",
            None,
            r#"{"account_token":"bogus","provider":"anthropic"}"#,
        )
        .await;
        assert!(bad.contains("401 Unauthorized"), "{bad}");

        // Valid Jcode account token exchanges for a grant AND imports Alice's BYOK key into AuthProxy.
        let exch = http_call(
            gw.addr(),
            "POST",
            "/v1/auth/exchange",
            None,
            r#"{"account_token":"jcode-acct-alice","provider":"anthropic","credentials":{"anthropic":"ALICE_BYOK_KEY"}}"#,
        )
        .await;
        assert!(exch.contains("200 OK"), "{exch}");
        let (_, json_body) = exch.split_once("\r\n\r\n").unwrap();
        let parsed: serde_json::Value = serde_json::from_str(json_body).unwrap();
        let grant = parsed["grant"].as_str().unwrap();
        assert_eq!(parsed["imported_providers"], 1);

        // Alice immediately executes a turn using her imported BYOK credential!
        let turn = http_call(
            gw.addr(),
            "POST",
            "/v1/sessions/s-byok/turn",
            Some(grant),
            r#"{"prompt":"hi","provider":"anthropic"}"#,
        )
        .await;
        assert!(turn.contains("200 OK") && turn.contains("Bearer ALICE_BYOK_KEY"), "{turn}");
    }

    #[tokio::test]
    async fn gateway_recovers_inflight_checkpoints_on_boot_and_handles_event_driven_reload() {
        let dir = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("reload-test-key"));
        let tenant = TenantId::remote("alice-resume").unwrap();

        // 1. Seed an interrupted in-flight checkpoint left by a previous binary before reload.
        let grant = signer.issue(&tenant, "anthropic", 60);
        let ctx = TenantContext::remote(
            tenant.clone(),
            dir.path(),
            "http://127.0.0.1:8787".to_string(),
            grant.clone(),
        )
        .unwrap();
        let cp = TurnCheckpoint {
            tenant_id: tenant.as_key().to_string(),
            session_id: "s-interrupted".to_string(),
            prompt: "finish refactor".to_string(),
            provider: "anthropic".to_string(),
            in_flight: true,
            updated_at_unix_s: now_unix_s(),
        };
        ctx.store
            .write_scoped(
                "sessions/s-interrupted.checkpoint.json",
                &serde_json::to_vec(&cp).unwrap(),
            )
            .unwrap();

        // 2. Boot the new gateway generation; it should detect & resume the checkpoint automatically.
        let exec: TurnExecutor = Arc::new(|_ctx, sid, req| {
            Box::pin(async move {
                Ok(TurnResult {
                    response: format!("resumed:{sid}:{}", req.prompt),
                })
            })
        });
        let reload: ReloadHandler = Arc::new(|req| {
            Box::pin(async move {
                Ok(format!(
                    "triggered reload for {}",
                    req.release_tag.unwrap_or_else(|| "latest".to_string())
                ))
            })
        });
        let gw = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse().unwrap(),
            dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer,
            GatewayHandlers {
                turn_executor: Some(exec),
                reload_handler: Some(reload),
                admin_token: Some(SecretString::new("release-hook-secret")),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Wait briefly for the background boot-resume task to finish.
        for _ in 0..40 {
            if let Ok(raw) = ctx.store.read_scoped("sessions/s-interrupted.json")
                && String::from_utf8_lossy(&raw).contains("resumed:s-interrupted:finish refactor")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let saved = String::from_utf8(
            ctx.store
                .read_scoped("sessions/s-interrupted.json")
                .unwrap(),
        )
        .unwrap();
        assert!(saved.contains("resumed:s-interrupted:finish refactor"), "{saved}");

        // Checkpoint should now be cleared (in_flight == false).
        let cleared: TurnCheckpoint = serde_json::from_slice(
            &ctx.store
                .read_scoped("sessions/s-interrupted.checkpoint.json")
                .unwrap(),
        )
        .unwrap();
        assert!(!cleared.in_flight);

        // 3. Event-driven POST /v1/admin/reload rejects unauth (401) and accepts valid admin token (202).
        let unauth = http_call(gw.addr(), "POST", "/v1/admin/reload", None, r#"{"release_tag":"v1.2.0"}"#).await;
        assert!(unauth.contains("401 Unauthorized"), "{unauth}");

        let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
        let body = r#"{"release_tag":"v1.2.0"}"#;
        let req = format!(
            "POST /v1/admin/reload HTTP/1.1\r\nHost: localhost\r\n{ADMIN_TOKEN_HEADER}: release-hook-secret\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(req.as_bytes()).await.unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();
        assert!(
            resp.contains("202 Accepted") && resp.contains("triggered reload for v1.2.0"),
            "{resp}"
        );
    }
}
