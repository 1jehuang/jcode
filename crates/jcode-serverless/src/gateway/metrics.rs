//! Gateway telemetry, host resource sampling, and per-tenant rate accounting.

use super::*;
use anyhow::Context;

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct WorkerSnapshot {
    pub tenant_id: String,
    pub session_id: String,
    pub workdir: Option<String>,
    pub connected_at_unix_s: u64,
    #[serde(default)]
    pub idle_since_unix_s: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct ClosedSessionSnapshot {
    pub session_id: String,
    pub tenant_id: String,
    pub closed_at_unix_s: Option<u64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_profile: Option<DiskProfile>,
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
    // Old gateways treated every in_flight=true as permission to execute.
    // Read that format, but never write records they could replay on downgrade.
    #[serde(rename = "unfinished", alias = "in_flight")]
    pub in_flight: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_turn_id: Option<String>,
    // Display only. Retain the identity across seals that clear pending_turn_id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) turn_clock: Option<(String, u64)>,
    /// A random queue identity, cleared durably before handing control to an
    /// executor. Legacy in-flight records cannot prove tools haven't run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_dispatch: Option<String>,
    /// A receipt, never a dispatch token. Old checkpoints lack proof that the
    /// last attempt committed rather than failing after a side effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) continuity: Option<super::continuity::Seal>,
    pub updated_at_unix_s: u64,
    /// Replay fence only. An attempt need not have committed a reply, and
    /// its identity never authorizes recovery or continuation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) recent_attempt_ids: Vec<String>,
    /// Verified provider/slot, not a bearer token. Older queues without this
    /// proof remain readable but cannot authorize even a fixed proxy grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) grant_provider: Option<String>,
}

impl TurnCheckpoint {
    pub(super) fn started_at_ms(&self, token: &str) -> Option<u64> {
        let (id, start) = self.turn_clock.as_ref()?;
        (!token.is_empty() && id == token && *start > 0).then_some(*start)
    }

    pub(super) fn can_dispatch(&self) -> bool {
        self.in_flight
            && self.provider != "worker"
            && self.grant_provider.as_deref() == Some(self.provider.as_str())
            && self.context.as_ref().is_none_or(|c| {
                c.inference_binding.is_none() && !c.worker_owns_loop && !c.worker_handles_tools
            })
            && self.pending_turn_id.as_deref().is_none_or(valid_session_id)
            && self
                .pending_dispatch
                .as_deref()
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_hardware: Option<TenantHardwareSnapshot>,
    pub ok: bool,
    #[serde(default)]
    pub version: String, // Deployment revision retained for existing status consumers.
    /// Semantic version of the running gateway, independent of the deployment revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_semver: Option<String>,
    #[serde(default)]
    pub binary_updated_at_unix_s: Option<u64>,
    pub uptime_secs: u64,
    pub proxy_endpoint: String,
    pub storage_root: String,
    #[serde(default)]
    pub draining: bool,
    pub active_turns: usize,
    pub total_turns: u64,
    pub failed_turns: u64,
    pub auth_rejections: u64,
    pub total_worker_connections: u64,
    pub tenants_seen: usize,
    #[serde(default)]
    pub resumed_on_boot: usize,
    #[serde(default)]
    pub working_sessions: Option<Vec<(String, String)>>,
    pub active_workers: Vec<WorkerSnapshot>,
    #[serde(default)]
    pub session_usage: Vec<SessionUsageSnapshot>,
    #[serde(default)]
    pub closed_sessions: Vec<ClosedSessionSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tenant_entitlements: Vec<TenantEntitlementSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub onboarding: Vec<super::TenantOnboardingSnapshot>,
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
            crate::gateway::oplog::log(format!("gateway CPU telemetry unavailable: {error:#}"));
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
                    crate::gateway::oplog::log(format!(
                        "gateway invalid RSS sample for {comm}: {error}"
                    ));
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
    // Gateway service only. Never cache a turn's account or its decision here.
    pub(super) device_verifier: Option<AccountVerifier>,
    pub(super) github: github::Relay,
    pub(super) github_deliveries: Arc<github::delivery::Deliveries>,
    pub(super) github_oauth: Option<Arc<github_oauth::Broker>>,
    #[cfg(target_os = "linux")]
    pub(super) phone_peers: continuity::phone::Peers,
    pub(super) hardware: super::hardware::Hardware,
    pub(super) idle: super::idle::Policy,
    pub(super) started_at: Instant,
    pub(super) proxy_endpoint: String,
    pub(super) storage_root: String,
    pub(super) draining: Arc<std::sync::atomic::AtomicBool>,
    pub(super) successor: Option<super::upgrade::Runtime>,
    pub(super) active_turns: usize,
    pub(super) total_turns: u64,
    pub(super) failed_turns: u64,
    pub(super) auth_rejections: u64,
    pub(super) total_worker_connections: u64,
    pub(super) tenants_seen: HashSet<String>,
    pub(super) resumed_on_boot: usize,
    pub(super) session_usage: super::session_usage::UsageRecords,
    entitlement_cache: usage::EntitlementCache,
    onboarding_cache: super::onboarding::OnboardingCache,
    disk_cache: super::disk::DiskCache,
    /// Active worker connections, keyed by a gateway-local connection id so a
    /// reconnect can replace an entry without an older connection's teardown
    /// removing the newer one.
    active_workers: Vec<(u64, WorkerSnapshot)>,
    pub(super) worker_links: HashMap<u64, Arc<worker::Binding>>,
    closed_sessions: Vec<ClosedSessionSnapshot>,
    pub(super) recent_turns: VecDeque<TurnSnapshot>,
    pub(super) tenant_turn_window: HashMap<String, VecDeque<Instant>>,
    pub(super) prev_cpu: Option<(u64, u64)>,
    pub(super) cancellations: Arc<super::cancellation::TurnCancellations>,
}

impl GatewayMetrics {
    pub(super) fn new(proxy_endpoint: String, storage_root: PathBuf) -> Self {
        let stored = super::inventory::stored_sessions(&storage_root);
        let mut session_usage = super::session_usage::UsageRecords::load(&storage_root);
        session_usage.backfill(&storage_root, &stored);
        Self {
            device_verifier: None,
            github: Default::default(),
            github_deliveries: Default::default(),
            github_oauth: github_oauth::Broker::from_host(),
            #[cfg(target_os = "linux")]
            phone_peers: Default::default(),
            hardware: Default::default(),
            idle: Default::default(),
            started_at: Instant::now(),
            proxy_endpoint,
            storage_root: storage_root.display().to_string(),
            draining: Default::default(),
            successor: None,
            active_turns: 0,
            total_turns: 0,
            failed_turns: 0,
            auth_rejections: 0,
            total_worker_connections: 0,
            tenants_seen: HashSet::new(),
            resumed_on_boot: 0,
            session_usage,
            entitlement_cache: Default::default(),
            onboarding_cache: Default::default(),
            disk_cache: Default::default(),
            active_workers: Vec::new(),
            worker_links: HashMap::new(),
            closed_sessions: Self::load_closed(&storage_root, stored),
            recent_turns: VecDeque::with_capacity(64),
            tenant_turn_window: HashMap::new(),
            prev_cpu: read_cpu_times(),
            cancellations: Arc::new(super::cancellation::TurnCancellations::default()),
        }
    }

    fn load_closed(
        root: &std::path::Path,
        stored: Vec<(String, String)>,
    ) -> Vec<ClosedSessionSnapshot> {
        let mut rows: Vec<ClosedSessionSnapshot> =
            match std::fs::File::open(root.join("closed_sessions.json")) {
                Ok(file) => serde_json::from_reader(file).unwrap_or_else(|error| {
                    crate::gateway::oplog::log(format!(
                        "gateway closed session history unavailable: {error}"
                    ));
                    Vec::new()
                }),
                Err(error) => {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        crate::gateway::oplog::log(format!(
                            "gateway closed session history unavailable: {error}"
                        ));
                    }
                    Vec::new()
                }
            };
        let known: std::collections::HashSet<_> = rows
            .iter()
            .map(|c| (c.tenant_id.clone(), c.session_id.clone()))
            .collect();
        rows.extend(stored.into_iter().filter(|key| !known.contains(key)).map(
            |(tenant_id, session_id)| ClosedSessionSnapshot {
                tenant_id,
                session_id,
                closed_at_unix_s: None,
            },
        ));
        rows
    }

    fn persist_closed(&self) -> Result<()> {
        let root = std::path::Path::new(&self.storage_root);
        std::fs::create_dir_all(root)?;
        let mut tmp = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(&mut tmp, &self.closed_sessions)?;
        tmp.as_file().sync_all()?;
        tmp.persist(root.join("closed_sessions.json"))?;
        Ok(())
    }

    pub(super) fn worker_opened(&mut self, mut worker: WorkerSnapshot) -> u64 {
        worker.idle_since_unix_s = self
            .active_workers
            .iter()
            .find(|(_, w)| w.tenant_id == worker.tenant_id && w.session_id == worker.session_id)
            .and_then(|(_, w)| w.idle_since_unix_s)
            .or(Some(worker.connected_at_unix_s));
        // Prune stale workers with the same tenant/session before adding the new one.
        self.active_workers.retain(|(_, w)| {
            !(w.tenant_id == worker.tenant_id && w.session_id == worker.session_id)
        });
        let before = self.closed_sessions.len();
        self.closed_sessions
            .retain(|c| c.session_id != worker.session_id || c.tenant_id != worker.tenant_id);
        if before != self.closed_sessions.len()
            && let Err(error) = self.persist_closed()
        {
            crate::gateway::oplog::log(format!(
                "gateway closed session history write failed: {error:#}"
            ));
        }
        self.total_worker_connections += 1;
        self.active_workers
            .push((self.total_worker_connections, worker));
        self.total_worker_connections
    }

    pub(super) fn turn_finished(&mut self, tenant: &str, session: &str, at: u64) {
        for (_, worker) in &mut self.active_workers {
            if worker.tenant_id == tenant && worker.session_id == session {
                worker.idle_since_unix_s = Some(at);
            }
        }
    }

    pub(super) fn worker_closed(&mut self, id: u64) {
        let Some(index) = self.active_workers.iter().position(|(key, _)| *key == id) else {
            return;
        };
        let (_, worker) = self.active_workers.remove(index);
        if self
            .active_workers
            .iter()
            .any(|(_, w)| w.session_id == worker.session_id && w.tenant_id == worker.tenant_id)
        {
            return;
        }
        self.closed_sessions.insert(
            0,
            ClosedSessionSnapshot {
                session_id: worker.session_id,
                tenant_id: worker.tenant_id,
                closed_at_unix_s: Some(now_unix_s()),
            },
        );
        if let Err(error) = self.persist_closed() {
            crate::gateway::oplog::log(format!(
                "gateway closed session history write failed: {error:#}"
            ));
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

    pub(super) fn snapshot(&mut self, authenticated_admin: bool) -> GatewayStatusSnapshot {
        let mut host =
            sample_host_resources(&mut self.prev_cpu, std::path::Path::new(&self.storage_root));
        host.disk_profile = self
            .disk_cache
            .get(std::path::Path::new(&self.storage_root));
        let mut connected_clients = sample_runtime_socket_clients();
        for (id, w) in &self.active_workers {
            connected_clients.push(ConnectedClientSnapshot {
                id: format!("worker:{id}"),
                kind: "exec-worker".to_string(),
                tenant_id: w.tenant_id.clone(),
                session_id: w.session_id.clone(),
                detail: w.workdir.clone().unwrap_or_else(|| "-".to_string()),
            });
        }
        let version = deployment_revision();
        let binary_updated_at_unix_s = match binary_updated_at() {
            Ok(value) => Some(value),
            Err(error) => {
                crate::gateway::oplog::log(format!(
                    "gateway binary timestamp unavailable: {error:#}"
                ));
                None
            }
        };
        GatewayStatusSnapshot {
            tenant_hardware: authenticated_admin.then(|| {
                self.hardware
                    .snapshot(std::path::Path::new(&self.storage_root))
            }),
            ok: true,
            version,
            runtime_semver: Some(jcode_build_meta::semver().to_owned()),
            binary_updated_at_unix_s,
            uptime_secs: self.started_at.elapsed().as_secs(),
            proxy_endpoint: self.proxy_endpoint.clone(),
            storage_root: self.storage_root.clone(),
            draining: self.draining.load(std::sync::atomic::Ordering::Acquire),
            active_turns: self.active_turns,
            total_turns: self.total_turns,
            failed_turns: self.failed_turns,
            auth_rejections: self.auth_rejections,
            total_worker_connections: self.total_worker_connections,
            tenants_seen: self.tenants_seen.len(),
            resumed_on_boot: self.resumed_on_boot,
            working_sessions: Some(self.cancellations.working_sessions()),
            active_workers: self.active_workers.iter().map(|(_, w)| w.clone()).collect(),
            closed_sessions: self.closed_sessions.clone(),
            session_usage: self.session_usage.snapshot(authenticated_admin),
            tenant_entitlements: self.entitlement_cache.get(
                authenticated_admin,
                std::path::Path::new(&self.storage_root),
            ),
            onboarding: self.onboarding_cache.get(
                authenticated_admin,
                std::path::Path::new(&self.storage_root),
            ),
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
            crate::gateway::oplog::log(format!("gateway invalid {label} memory sample: {error}"));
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

pub(super) fn deployment_revision() -> String {
    match jcode_env::var("JCODE_RUNTIME_VERSION") {
        Ok(value) if !value.trim().is_empty() => value,
        Ok(_) | Err(std::env::VarError::NotPresent) => {
            format!("v{}", env!("CARGO_PKG_VERSION"))
        }
        Err(error) => {
            crate::gateway::oplog::log(format!("gateway runtime version unavailable: {error}"));
            format!("v{}", env!("CARGO_PKG_VERSION"))
        }
    }
}

#[cfg(test)]
mod closure_tests {
    use super::*;

    #[test]
    fn closure_requires_last_worker_and_survives_restart_until_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let new = || GatewayMetrics::new(String::new(), dir.path().to_owned());
        let worker = |tenant: &str| WorkerSnapshot {
            tenant_id: tenant.into(),
            session_id: "same".into(),
            workdir: None,
            connected_at_unix_s: 1,
            idle_since_unix_s: None,
        };
        let mut metrics = new();
        let a = metrics.worker_opened(worker("a"));
        let a2 = metrics.worker_opened(worker("a"));
        let b = metrics.worker_opened(worker("b"));
        metrics.worker_closed(a);
        assert!(metrics.closed_sessions.is_empty());
        metrics.worker_closed(b);
        metrics.worker_closed(a2);
        let mut restored = new();
        assert_eq!(metrics.closed_sessions, restored.closed_sessions);
        assert_eq!(restored.closed_sessions.len(), 2);
        assert_eq!(restored.closed_sessions[0].tenant_id, "a");
        assert!(
            restored.closed_sessions[0]
                .closed_at_unix_s
                .is_some_and(|s| s > 0)
        );
        restored.worker_opened(worker("a"));
        let snapshot = new().snapshot(false);
        assert_eq!(snapshot.closed_sessions.len(), 1);
        assert_eq!(snapshot.closed_sessions[0].tenant_id, "b");
        let mut legacy = serde_json::to_value(snapshot).unwrap();
        assert!(legacy.get("tenant_entitlements").is_none());
        legacy.as_object_mut().unwrap().remove("runtime_semver");
        legacy.as_object_mut().unwrap().remove("closed_sessions");
        let legacy: GatewayStatusSnapshot = serde_json::from_value(legacy).unwrap();
        assert!(legacy.closed_sessions.is_empty());
        assert!(legacy.tenant_entitlements.is_empty());
        assert_eq!(legacy.runtime_semver, None);
    }
}
