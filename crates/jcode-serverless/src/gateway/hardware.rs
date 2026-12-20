//! Partial host attribution, not a bill. Only the CPU actually spent polling a
//! live/resumed tenant executor is identifiable. I/O waits, separately spawned
//! tasks, proxy, remote workers, shared RSS and all other overhead are unassigned.
use super::TurnExecutor;
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

const WINDOW: u64 = 10;
const MAX_TENANTS: usize = 1024;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TenantHardwareSnapshot {
    pub instance_id: Option<String>,
    /// Fraction of full host vCPU capacity in the last completed window.
    pub turn_cpu_host_shares: BTreeMap<String, f64>,
    /// None during warmup or when measurement was unavailable/incomplete.
    pub turn_cpu_window_secs: Option<u64>,
    /// Logical lengths of regular files directly in each tenant's sessions directory.
    /// Not RSS, provisioned EBS capacity or a dollar amount. Missing is unknown.
    pub tenant_session_disk_bytes: BTreeMap<String, u64>,
    pub disk_sample_unix_s: Option<u64>,
    /// Same CPU measure as `turn_cpu_host_shares`, split per tenant then session.
    pub session_cpu_host_shares: BTreeMap<String, BTreeMap<String, f64>>,
    /// Logical length of each `<session>.json`, per tenant then session.
    pub session_disk_bytes: BTreeMap<String, BTreeMap<String, u64>>,
    /// Peak net heap held by each session's running (or most recent) turn,
    /// per tenant then session. Only allocations made while polling the turn
    /// future are counted. Empty when allocator metering is not installed.
    pub session_ram_bytes: BTreeMap<String, BTreeMap<String, u64>>,
}

#[derive(Default, Clone, Copy)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct RamEntry {
    held: i64,
    peak: i64,
    live: u32,
}
#[derive(Default)]
struct Ram {
    entries: Mutex<BTreeMap<(String, String), RamEntry>>,
}
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Ram {
    fn with(&self, key: &(String, String), f: impl FnOnce(&mut RamEntry)) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if !map.contains_key(key) {
            if map.len() >= MAX_TENANTS * 4 {
                let idle = map
                    .iter()
                    .find(|(_, e)| e.live == 0)
                    .map(|(k, _)| k.clone());
                match idle {
                    Some(k) => {
                        map.remove(&k);
                    }
                    None => return,
                }
            }
            map.insert(key.clone(), RamEntry::default());
        }
        if let Some(e) = map.get_mut(key) {
            f(e)
        }
    }
    fn start(&self, key: &(String, String)) {
        self.with(key, |e| {
            if e.live == 0 {
                *e = RamEntry::default();
            }
            e.live += 1;
        })
    }
    fn add(&self, key: &(String, String), delta: i64) {
        self.with(key, |e| {
            e.held = e.held.saturating_add(delta).max(0);
            e.peak = e.peak.max(e.held);
        })
    }
    fn finish(&self, key: &(String, String)) {
        self.with(key, |e| {
            e.live = e.live.saturating_sub(1);
            if e.live == 0 {
                e.held = 0;
            }
        })
    }
    fn snapshot(&self) -> BTreeMap<String, BTreeMap<String, u64>> {
        let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
        for ((t, s), e) in map.iter() {
            out.entry(t.clone())
                .or_default()
                .insert(s.clone(), e.peak.max(0) as u64);
        }
        out
    }
}
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct RamGuard(Arc<Ram>, (String, String));
impl Drop for RamGuard {
    fn drop(&mut self) {
        self.0.finish(&self.1)
    }
}

#[derive(Default)]
struct Bucket {
    epoch: u64,
    nanos: BTreeMap<(String, String), u64>,
    overflow: bool,
}
struct Cpu {
    start: Instant,
    buckets: Mutex<[Bucket; 2]>,
}
impl Default for Cpu {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            buckets: Default::default(),
        }
    }
}
impl Cpu {
    fn epoch(&self) -> u64 {
        self.start.elapsed().as_secs() / WINDOW
    }
    // Only the Linux executor wrapper (and tests) record CPU time.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn record(&self, epoch: u64, tenant: &str, session: &str, nanos: u64) {
        let mut state = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let b = &mut state[(epoch % 2) as usize];
        if b.epoch > epoch {
            return;
        }
        if b.epoch != epoch {
            *b = Bucket {
                epoch,
                ..Default::default()
            };
        }
        let key = (tenant.to_owned(), session.to_owned());
        if let Some(n) = b.nanos.get_mut(&key) {
            *n = n.saturating_add(nanos)
        } else if b.nanos.len() < MAX_TENANTS * 4 {
            b.nanos.insert(key, nanos);
        } else {
            b.overflow = true;
        }
    }
    #[cfg(test)]
    /// Per-tenant shares, summed over that tenant's sessions.
    fn shares(&self, epoch: u64, cores: usize) -> Option<BTreeMap<String, f64>> {
        let mut out = BTreeMap::new();
        for (tenant, sessions) in self.session_shares(epoch, cores)? {
            out.insert(tenant, sessions.values().sum());
        }
        Some(out)
    }
    fn session_shares(
        &self,
        epoch: u64,
        cores: usize,
    ) -> Option<BTreeMap<String, BTreeMap<String, f64>>> {
        let prior = epoch.checked_sub(1)?;
        let state = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let b = &state[(prior % 2) as usize];
        if cores == 0 || b.epoch > prior || (b.epoch == prior && b.overflow) {
            return None;
        }
        if b.epoch != prior {
            return Some(Default::default());
        }
        let capacity = cores as f64 * WINDOW as f64 * 1e9;
        let sum: f64 = b.nanos.values().map(|&n| n as f64).sum();
        if sum > capacity {
            return None;
        }
        let mut out: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
        for ((t, session), &n) in &b.nanos {
            out.entry(t.clone())
                .or_default()
                .insert(session.clone(), n as f64 / capacity);
        }
        Some(out)
    }
}

type DiskSample = BTreeMap<String, (u64, BTreeMap<String, u64>)>;

#[derive(Default)]
pub(super) struct Hardware {
    cpu: Arc<Cpu>,
    ram: Arc<Ram>,
    cores: Option<usize>,
    instance_id: Option<String>,
    disk_at: Option<Instant>,
    disk: Option<(u64, DiskSample)>,
    pending: Option<mpsc::Receiver<(u64, DiskSample)>>,
}
impl Hardware {
    pub(super) fn wrap(&mut self, executor: TurnExecutor) -> TurnExecutor {
        #[cfg(target_os = "linux")]
        {
            // Host online CPUs, not this process's affinity or container quota.
            self.cores = fs::read_to_string("/proc/stat")
                .ok()
                .map(|s| {
                    s.lines()
                        .filter(|l| {
                            l.strip_prefix("cpu")
                                .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
                        })
                        .count()
                })
                .filter(|&n| n > 0);
            self.instance_id = fs::read_to_string("/var/lib/cloud/data/instance-id")
                .ok()
                .and_then(|s| {
                    let id = s.trim();
                    let hex = id.strip_prefix("i-")?;
                    (matches!(hex.len(), 8 | 17) && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                        .then(|| id.to_owned())
                });
            let cpu = self.cpu.clone();
            let ram = self.ram.clone();
            Arc::new(move |ctx, session, req| {
                let tenant = ctx.tenant_id().as_key().to_owned();
                let session_id = session.clone();
                let ram_key = (tenant.clone(), session_id.clone());
                let heap_before = crate::alloc_meter::thread_net_bytes();
                let mut fut = executor(ctx, session, req);
                if let (Some(a), Some(b)) = (heap_before, crate::alloc_meter::thread_net_bytes()) {
                    ram.start(&ram_key);
                    ram.add(&ram_key, b - a);
                }
                let guard = heap_before.map(|_| RamGuard(ram.clone(), ram_key));
                let cpu = cpu.clone();
                Box::pin(std::future::poll_fn(move |cx| {
                    use rustix::time::{ClockId, clock_gettime};
                    let epoch = cpu.epoch();
                    let heap_start = crate::alloc_meter::thread_net_bytes();
                    let start = clock_gettime(ClockId::ThreadCPUTime);
                    let result = fut.as_mut().poll(cx);
                    let end = clock_gettime(ClockId::ThreadCPUTime);
                    if let (Some(g), Some(a), Some(b)) =
                        (&guard, heap_start, crate::alloc_meter::thread_net_bytes())
                    {
                        g.0.add(&g.1, b - a);
                    }
                    // Never charge across a window boundary. Drop that work instead.
                    if cpu.epoch() == epoch
                        && let Some(d) = end.checked_sub(start)
                        && let Ok(d) = Duration::try_from(d)
                    {
                        cpu.record(
                            epoch,
                            &tenant,
                            &session_id,
                            d.as_nanos().min(u64::MAX.into()) as u64,
                        );
                    }
                    result
                }))
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            executor
        }
    }
    pub(super) fn snapshot(&mut self, root: &Path) -> TenantHardwareSnapshot {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(v) => {
                    self.disk = Some(v);
                    self.pending = None
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.pending.is_none()
            && self
                .disk_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(300))
        {
            self.disk_at = Some(Instant::now());
            let root = root.to_owned();
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new()
                .name("tenant-session-bytes".into())
                .spawn(move || {
                    let _ = tx.send((super::metrics::now_unix_s(), session_bytes(&root)));
                })
                .is_ok()
            {
                self.pending = Some(rx)
            }
        }
        let sessions = self
            .cores
            .and_then(|cores| self.cpu.session_shares(self.cpu.epoch(), cores));
        let shares = sessions.as_ref().map(|m| {
            m.iter()
                .map(|(t, s)| (t.clone(), s.values().sum()))
                .collect::<BTreeMap<_, f64>>()
        });
        let disk = self.disk.as_ref().map(|d| &d.1);
        TenantHardwareSnapshot {
            instance_id: self.instance_id.clone(),
            turn_cpu_window_secs: shares.as_ref().map(|_| WINDOW),
            turn_cpu_host_shares: shares.unwrap_or_default(),
            session_cpu_host_shares: sessions.unwrap_or_default(),
            tenant_session_disk_bytes: disk
                .map(|d| d.iter().map(|(t, (n, _))| (t.clone(), *n)).collect())
                .unwrap_or_default(),
            session_disk_bytes: disk
                .map(|d| d.iter().map(|(t, (_, s))| (t.clone(), s.clone())).collect())
                .unwrap_or_default(),
            disk_sample_unix_s: self.disk.as_ref().map(|d| d.0),
            session_ram_bytes: self.ram.snapshot(),
        }
    }
}

fn real_dir(path: &Path) -> Option<fs::ReadDir> {
    fs::symlink_metadata(path)
        .ok()?
        .is_dir()
        .then(|| fs::read_dir(path).ok())
        .flatten()
}
fn session_bytes(root: &Path) -> DiskSample {
    let mut out = BTreeMap::new();
    let mut budget = 32768usize;
    let Some(entries) = real_dir(&root.join("tenants")) else {
        return out;
    };
    for entry in entries.take(MAX_TENANTS).flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !super::valid_session_id(&name) {
            continue;
        }
        let Some(mut files) = real_dir(&entry.path().join("sessions")) else {
            continue;
        };
        let mut per_session = BTreeMap::new();
        let size = files.try_fold(0u64, |sum, file| {
            budget = budget.checked_sub(1)?;
            let path = file.ok()?.path();
            let meta = fs::symlink_metadata(&path).ok()?;
            let len = if meta.is_file() { meta.len() } else { 0 };
            if meta.is_file()
                && let Some(id) = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(".json"))
            {
                per_session.insert(id.to_owned(), len);
            }
            sum.checked_add(len)
        });
        if let Some(n) = size {
            out.insert(name, (n, per_session));
        }
        if budget == 0 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_leave_unobserved_capacity_unallocated() {
        let cpu = Cpu::default();
        assert!(cpu.shares(0, 2).is_none());
        cpu.record(0, "a", "s", 2_000_000_000);
        cpu.record(0, "b", "s", 1_000_000_000);
        let shares = cpu.shares(1, 2).unwrap();
        assert_eq!((shares["a"], shares["b"]), (0.1, 0.05));
        assert!(cpu.shares(2, 2).unwrap().is_empty());
        cpu.record(2, "bad", "s", 20_000_000_001);
        assert!(cpu.shares(3, 2).is_none());
        for index in 0..=MAX_TENANTS * 4 {
            cpu.record(3, &index.to_string(), "s", 1);
        }
        assert!(cpu.shares(4, 2).is_none());
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn executor_cpu_is_measured_even_on_error_but_not_while_asleep() {
        let mut hw = Hardware::default();
        let exec = hw.wrap(Arc::new(|_, _, _| {
            Box::pin(async {
                std::thread::sleep(Duration::from_millis(100));
                anyhow::bail!("expected")
            })
        }));
        let req = serde_json::from_value(serde_json::json!({"prompt":"test"})).unwrap();
        assert!(
            exec(
                crate::TenantContext::local("unused".into()),
                "s".into(),
                req
            )
            .await
            .is_err()
        );
        let shares = hw.cpu.shares(1, 1).unwrap();
        assert!(shares["local"] > 0. && shares["local"] < 0.005);
    }
    #[cfg(unix)]
    #[test]
    fn disk_counts_logical_session_bytes_only_and_never_follows_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (tenant, size) in [("a", 5), ("b", 17)] {
            let d = root.join("tenants").join(tenant).join("sessions");
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("s.json"), vec![0; size]).unwrap();
        }
        std::os::unix::fs::symlink(
            root.join("tenants/b/sessions/s.json"),
            root.join("tenants/a/sessions/link"),
        )
        .unwrap();
        std::os::unix::fs::symlink(root.join("tenants/a"), root.join("tenants/c")).unwrap();
        let got = session_bytes(root);
        assert_eq!((got["a"].0, got["b"].0), (5, 17));
        assert_eq!(got["b"].1, BTreeMap::from([("s".into(), 17)]));
        assert_eq!(got.len(), 2);
    }
    #[test]
    fn status_requires_authenticated_admin_and_old_status_deserializes() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = super::super::metrics::GatewayMetrics::new("".into(), dir.path().into());
        let old = serde_json::to_value(m.snapshot(false)).unwrap();
        assert!(old.get("tenant_hardware").is_none());
        assert!(
            serde_json::from_value::<super::super::GatewayStatusSnapshot>(old)
                .unwrap()
                .tenant_hardware
                .is_none()
        );
        assert!(
            m.snapshot(true)
                .tenant_hardware
                .unwrap()
                .turn_cpu_window_secs
                .is_none()
        );
    }
}
