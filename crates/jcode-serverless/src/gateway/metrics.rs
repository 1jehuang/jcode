//! Gateway telemetry, host resource sampling, and per-tenant rate accounting.

use super::*;
use anyhow::Context;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<super::TurnContext>,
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
    /// Account email associated with this tenant, loaded from account.json if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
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
    let Ok(output) = jcode_env::command("ss").args(["-xp"]).output() else {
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
            let peer_id = line.split_whitespace().nth(5).unwrap_or("-");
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
    match read_cpu_times_result() {
        Ok(times) => Some(times),
        Err(error) => {
            eprintln!("gateway CPU telemetry unavailable: {error:#}");
            None
        }
    }
}

fn read_cpu_times_result() -> Result<(u64, u64)> {
    let stat = std::fs::read_to_string("/proc/stat")?;
    let line = stat.lines().next().context("missing aggregate CPU row")?;
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()?;
    anyhow::ensure!(nums.len() >= 4, "incomplete aggregate CPU row");
    let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
    let total: u64 = nums.iter().sum();
    Ok((idle, total))
}

fn sample_memory_profile(storage_root: &std::path::Path, mem_used_mb: u64) -> MemoryProfile {
    let mut prof = MemoryProfile::default();

    if let Ok(out) = jcode_env::command("ps")
        .args(["-eo", "comm=,rss="])
        .output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let Some(comm) = parts.next() else { continue };
            let Some(rss) = parts.next() else { continue };
            let rss_kb: u64 = match rss.parse() {
                Ok(value) => value,
                Err(error) => {
                    eprintln!("gateway invalid RSS sample for {comm}: {error}");
                    continue;
                }
            };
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
                total_kb = parse_meminfo_kb(rest, "MemTotal");
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = parse_meminfo_kb(rest, "MemAvailable");
            }
        }
        res.mem_total_mb = total_kb / 1024;
        res.mem_used_mb = total_kb.saturating_sub(avail_kb) / 1024;
    }

    if let Ok(out) = jcode_env::command("df").args(["-k", "/"]).output()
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

pub(super) struct GatewayMetrics {
    pub(super) started_at: Instant,
    pub(super) proxy_endpoint: String,
    pub(super) storage_root: String,
    pub(super) active_turns: usize,
    pub(super) total_turns: u64,
    pub(super) failed_turns: u64,
    pub(super) auth_rejections: u64,
    pub(super) total_worker_connections: u64,
    pub(super) tenants_seen: HashSet<String>,
    pub(super) resumed_on_boot: usize,
    /// Active worker connections, keyed by a gateway-local connection id so a
    /// reconnect can replace an entry without an older connection's teardown
    /// removing the newer one.
    pub(super) active_workers: Vec<(u64, WorkerSnapshot)>,
    pub(super) next_worker_conn_id: u64,
    pub(super) recent_turns: VecDeque<TurnSnapshot>,
    pub(super) tenant_turn_window: HashMap<String, VecDeque<Instant>>,
    pub(super) prev_cpu: Option<(u64, u64)>,
    pub(super) cancellations: Arc<super::cancellation::TurnCancellations>,
}

impl GatewayMetrics {
    pub(super) fn new(proxy_endpoint: String, storage_root: PathBuf) -> Self {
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
            next_worker_conn_id: 1,
            recent_turns: VecDeque::with_capacity(64),
            tenant_turn_window: HashMap::new(),
            prev_cpu: read_cpu_times(),
            cancellations: Arc::new(super::cancellation::TurnCancellations::default()),
        }
    }

    /// Returns `true` if tenant is allowed to start a turn under the per-minute cap.
    pub(super) fn check_rate_limit(&mut self, tenant_key: &str, max_per_min: usize) -> bool {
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

    pub(super) fn snapshot(&mut self) -> GatewayStatusSnapshot {
        let host =
            sample_host_resources(&mut self.prev_cpu, std::path::Path::new(&self.storage_root));
        let mut connected_clients = sample_runtime_socket_clients();
        for (_, w) in &self.active_workers {
            connected_clients.push(ConnectedClientSnapshot {
                id: format!("worker:{}", w.session_id),
                kind: "exec-worker".to_string(),
                tenant_id: w.tenant_id.clone(),
                session_id: w.session_id.clone(),
                detail: w.workdir.clone().unwrap_or_else(|| "-".to_string()),
            });
        }
        let version = match jcode_env::var("JCODE_RUNTIME_VERSION") {
            Ok(value) if !value.trim().is_empty() => value,
            Ok(_) | Err(std::env::VarError::NotPresent) => {
                format!("v{}", env!("CARGO_PKG_VERSION"))
            }
            Err(error) => {
                eprintln!("gateway runtime version unavailable: {error}");
                format!("v{}", env!("CARGO_PKG_VERSION"))
            }
        };
        let binary_updated_at_unix_s = match binary_updated_at() {
            Ok(value) => Some(value),
            Err(error) => {
                eprintln!("gateway binary timestamp unavailable: {error:#}");
                None
            }
        };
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
            active_workers: self
                .active_workers
                .iter()
                .map(|(_, w)| w.clone())
                .collect(),
            recent_turns: self.recent_turns.iter().cloned().collect(),
            host: Some(host),
            connected_clients,
            vault: Vec::new(),
        }
    }
}

/// Removes a worker's `active_workers` entry when its connection handler ends,
/// whether that is a clean close, an error, or task cancellation.
pub(super) struct ActiveWorkerGuard {
    metrics: Arc<StdMutex<GatewayMetrics>>,
    conn_id: u64,
}

impl ActiveWorkerGuard {
    pub(super) fn new(metrics: Arc<StdMutex<GatewayMetrics>>, conn_id: u64) -> Self {
        Self { metrics, conn_id }
    }
}

impl Drop for ActiveWorkerGuard {
    fn drop(&mut self) {
        self.metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_workers
            .retain(|(id, _)| *id != self.conn_id);
    }
}

fn parse_meminfo_kb(value: &str, label: &str) -> u64 {
    match value.split_whitespace().next().unwrap_or("").parse() {
        Ok(value) => value,
        Err(error) => {
            eprintln!("gateway invalid {label} memory sample: {error}");
            0
        }
    }
}

fn binary_updated_at() -> Result<u64> {
    let path = std::env::current_exe()?;
    Ok(std::fs::metadata(path)?
        .modified()?
        .duration_since(UNIX_EPOCH)?
        .as_secs())
}

pub(super) fn now_unix_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
