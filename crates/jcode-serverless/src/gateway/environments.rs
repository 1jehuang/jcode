//! Display-only execution history. Never derive a visit from model text, tool
//! arguments, or a device advertisement. Only completed selections and actual
//! dispatches update this ledger. No lookup here can return a worker or grant.
use super::*;
mod presence;
#[cfg(test)]
mod tests;
use crate::TenantStore;
use cancellation::LiveProgress;
use jcode_provider_core::{
    ExecutionEnvironment as Row, ExecutionEnvironmentKind as Kind,
    ExecutionEnvironmentState as State, MAX_EXECUTION_ENVIRONMENTS as LIMIT,
};
use std::io::Read;
use std::sync::{
    LazyLock, Weak,
    atomic::{AtomicBool, Ordering},
};

/// Persist only a validated machine label or a chat-specific digest of a
/// verified guest identity. The digest is never included in a client payload.
#[derive(Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ExecutionTarget {
    Device(String),
    Sandbox([u8; 32]),
}

impl ExecutionTarget {
    fn valid(&self) -> bool {
        match self {
            Self::Device(name) => valid_device_name(name),
            Self::Sandbox(_) => true,
        }
    }
}

#[derive(Default)]
struct Usage {
    online: Option<Weak<AtomicBool>>,
    pending: usize,
}

struct History {
    mobile: Option<presence::Mobile>,
    rows: Vec<(ExecutionTarget, Usage)>,
    report: Weak<LiveProgress>,
}

fn path(id: &str, mobile: bool) -> PathBuf {
    let namespace = if mobile { "mobile" } else { "native" };
    PathBuf::from("environment-history")
        .join(namespace)
        .join(id)
}

impl History {
    fn load(store: &TenantStore, path: &PathBuf, mobile: Option<&str>) -> Self {
        let mut rows = Vec::new();
        // Missing or malformed display data never prevents reopening a chat.
        if let Ok(file) = store.scoped_reader(path)
            && let Ok(keys) =
                serde_json::from_reader::<_, Vec<ExecutionTarget>>(file.take(16 * 1024))
        {
            for key in keys.into_iter().take(LIMIT) {
                if key.valid() && !rows.iter().any(|(k, _)| *k == key) {
                    rows.push((key, Usage::default()));
                }
            }
        }
        Self {
            mobile: mobile.map(|id| presence::Mobile::for_chat(store.tenant_id(), id)),
            rows,
            report: Weak::new(),
        }
    }

    fn snapshot(&self) -> Vec<Row> {
        let mut number = 0;
        self.rows
            .iter()
            .map(|(key, usage)| {
                let (kind, name) = match key {
                    ExecutionTarget::Device(name) => (Kind::Device, name.clone()),
                    ExecutionTarget::Sandbox(_) => {
                        number += 1;
                        (Kind::Sandbox, format!("Sandbox {number}"))
                    }
                };
                let state = if usage.pending != 0 {
                    State::Busy
                } else if let Some(mobile) = &self.mobile {
                    if mobile.connected(key) {
                        State::Idle
                    } else {
                        State::Offline
                    }
                } else if usage.online.as_ref().is_some_and(|live| {
                    !live
                        .upgrade()
                        .is_some_and(|alive| alive.load(Ordering::Acquire))
                }) {
                    State::Offline
                } else {
                    State::Idle
                };
                Row { kind, name, state }
            })
            .collect()
    }

    fn publish(&self) {
        if let Some(live) = self.report.upgrade() {
            let rows = self.snapshot();
            live.update(|progress| {
                if progress.execution_environments.as_ref() != Some(&rows) {
                    progress.execution_environments = Some(rows);
                    progress.seq += 1;
                }
            });
        }
    }
}

// A background job may outlive an HTTP response. Retain a weak lookup while
// there is a turn or job, without holding an old turn's transcript in memory.
static CURRENT: LazyLock<StdMutex<HashMap<String, Weak<EnvironmentActivity>>>> =
    LazyLock::new(Default::default);

pub struct EnvironmentActivity {
    scope: String,
    store: TenantStore,
    path: PathBuf,
    history: StdMutex<History>,
}

impl EnvironmentActivity {
    /// Called after session ownership and turn admission, never on listing.
    pub fn begin(ctx: &TenantContext, id: &str) -> Option<Arc<Self>> {
        if ctx.tenant_id().is_local() || !valid_session_id(id) {
            return None;
        }
        let progress = cancellation::current_progress()?;
        let scope = ctx.execution_scope(id);
        let activity = Self::lookup(&scope).unwrap_or_else(|| {
            let mobile = ctx.mobile_workspace(id).is_some();
            let path = path(id, mobile);
            let history = History::load(ctx.store(), &path, mobile.then_some(id));
            let activity = Arc::new(Self {
                scope: scope.clone(),
                store: ctx.store().clone(),
                path,
                history: StdMutex::new(history),
            });
            CURRENT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(scope, Arc::downgrade(&activity));
            activity
        });
        {
            let mut history = activity.history.lock().unwrap_or_else(|e| e.into_inner());
            history.report = Arc::downgrade(&progress);
            history.publish();
        }
        Some(activity)
    }

    fn lookup(scope: &str) -> Option<Arc<Self>> {
        CURRENT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(scope)?
            .upgrade()
    }

    /// Serialize receipt capture with publish. Late work still updates the
    /// chat's history, but cannot change this turn's last progress frame.
    pub(super) fn capture_receipt(scope: &str, progress: &LiveProgress) -> Option<Vec<Row>> {
        let activity = Self::lookup(scope);
        let mut history = activity
            .as_ref()
            .map(|a| a.history.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(history) = &mut history
            && std::ptr::eq(history.report.as_ptr(), progress)
        {
            history.report = Weak::new();
        }
        progress.snapshot().execution_environments.clone()
    }

    /// A bound child can start work after its coordinator's turn finishes.
    /// Retain the display ledger between calls, never a transport, workspace
    /// capability, live reporter or authorization to execute a tool.
    #[must_use]
    pub fn worker_lifetime(scope: &str) -> impl Send + Sync + use<> {
        Self::lookup(scope)
    }

    /// Hold with the connection, not the turn. Availability alone is never a visit.
    pub fn connected(
        scope: &str,
        key: ExecutionTarget,
        alive: &Arc<AtomicBool>,
    ) -> impl Drop + use<> {
        presence::Registration::new(scope.to_owned(), key, alive)
    }

    pub fn refresh(scope: &str) {
        if let Some(activity) = Self::lookup(scope) {
            activity
                .history
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .publish();
        }
    }

    /// Rebind liveness only for already visited native targets. A replacement
    /// socket need not receive a tool before it can be shown as online. Never
    /// create rows here or use native presence for direct phone chats.
    pub fn refresh_native(scope: &str, live: &HashMap<ExecutionTarget, Weak<AtomicBool>>) {
        if let Some(activity) = Self::lookup(scope) {
            let mut history = activity.history.lock().unwrap_or_else(|e| e.into_inner());
            if history.mobile.is_none() {
                for (key, usage) in &mut history.rows {
                    // None means unobserved. A missing live binding is known offline.
                    usage.online = Some(live.get(key).map_or_else(Weak::new, Weak::clone));
                }
                history.publish();
            }
        }
    }

    /// An idle visit records a successful explicit switch. For an actual
    /// request, the returned guard follows that request through cancellation,
    /// concurrent tools, background adoption and eventual delivery.
    pub fn observe(
        scope: &str,
        key: ExecutionTarget,
        online: &Arc<AtomicBool>,
        busy: bool,
    ) -> Option<ExecutionWork> {
        if !key.valid() {
            return None;
        }
        let activity = Self::lookup(scope)?;
        let mut history = activity.history.lock().unwrap_or_else(|e| e.into_inner());
        let index = if let Some(index) = history.rows.iter().position(|(k, _)| *k == key) {
            index
        } else {
            if history.rows.len() >= LIMIT {
                return None;
            }
            history.rows.push((key, Usage::default()));
            // Membership changes are infrequent and bounded. Do not write on
            // progress samples, tool starts/completions or idle transitions.
            let keys: Vec<_> = history.rows.iter().map(|(k, _)| k).collect();
            if let Ok(bytes) = serde_json::to_vec(&keys)
                && activity
                    .store
                    .replace_scoped(&activity.path, &bytes)
                    .is_err()
            {
                oplog::log("environment history unavailable for reattachment");
            }
            history.rows.len() - 1
        };
        let usage = &mut history.rows[index].1;
        usage.online = Some(Arc::downgrade(online));
        usage.pending += usize::from(busy);
        history.publish();
        drop(history);
        busy.then(|| ExecutionWork { activity, index })
    }
}

impl Drop for EnvironmentActivity {
    fn drop(&mut self) {
        let mut active = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
        if active
            .get(&self.scope)
            .is_some_and(|weak| std::ptr::eq(weak.as_ptr(), self))
        {
            active.remove(&self.scope);
        }
    }
}

pub struct ExecutionWork {
    activity: Arc<EnvironmentActivity>,
    index: usize,
}

impl Drop for ExecutionWork {
    fn drop(&mut self) {
        let mut history = self
            .activity
            .history
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        history.rows[self.index].1.pending -= 1;
        history.publish();
    }
}

pub(super) fn mobile_snapshot(ctx: &TenantContext, id: &str) -> Vec<Row> {
    if !valid_mobile_id(id) {
        return vec![];
    }
    let scope = ctx.tenant_id().session_key(&format!("mobile::{id}"));
    if let Some(activity) = EnvironmentActivity::lookup(&scope) {
        return activity
            .history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot();
    }
    History::load(ctx.store(), &path(id, true), Some(id)).snapshot()
}

pub(super) fn clear_mobile(ctx: &TenantContext, id: &str) -> Result<()> {
    anyhow::ensure!(valid_mobile_id(id));
    let scope = ctx.tenant_id().session_key(&format!("mobile::{id}"));
    CURRENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&scope);
    let saved = path(id, true);
    if ctx.store().read_optional(&saved)?.is_some() {
        ctx.store().remove_scoped(saved)?;
    }
    Ok(())
}
