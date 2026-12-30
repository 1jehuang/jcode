use crate::serverless_client::daemon_pool;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

const TEMP_SERVER_ENV: &str = "JCODE_TEMP_SERVER";
const SERVER_SCOPE_ENV: &str = "JCODE_SERVER_SCOPE";
const OWNER_PID_ENV: &str = "JCODE_SERVER_OWNER_PID";
// Client-side provenance only. Never enable the daemon's temporary policy
// just because a subprocess inherited this marker.
const RUN_OWNER_ENV: &str = "JCODE_PER_RUN_SERVER_OWNER_PID";
const TEMP_IDLE_SECS_ENV: &str = "JCODE_TEMP_SERVER_IDLE_SECS";
const DEFAULT_TEMP_IDLE_SECS: u64 = 30 * 60;
const TEMP_SERVER_EXIT_CODE: i32 = super::EXIT_IDLE_TIMEOUT;

/// Wait (bounded) for an in-flight session save before the process exits.
/// Exiting between a checkpoint's snapshot write and journal delete used to
/// duplicate history on the next load (#1632).
pub(crate) async fn drain_session_saves_before_exit() {
    crate::logging::info("Server shutting down gracefully, draining session saves");
    let drained = tokio::task::spawn_blocking(|| {
        crate::session::drain_saves_for_shutdown(Duration::from_secs(5))
    })
    .await
    .unwrap_or(false);
    if !drained {
        crate::logging::warn("Shutdown: a session save was still running after 5s; exiting anyway");
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TemporaryServerPolicy {
    pub(crate) owner_pid: Option<u32>,
    pub(crate) idle_timeout_secs: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct TemporaryServerMetadata {
    schema_version: u32,
    scope: String,
    pid: u32,
    ppid: Option<u32>,
    owner_pid: Option<u32>,
    started_at: String,
    socket_path: String,
    debug_socket_path: String,
    idle_timeout_secs: u64,
    argv: Vec<String>,
}

fn per_run_socket(owner: u32) -> String {
    format!("/tmp/jcode-serverless-{owner}.sock")
}

fn matches_run_owner(socket: &Path, owner: u32) -> bool {
    owner > 0
        && (socket == Path::new(&per_run_socket(owner))
            || socket
                .to_str()
                .and_then(|path| path.strip_prefix(&format!("/tmp/jcode-local-{owner}-")))
                .and_then(|name| name.strip_suffix(".sock"))
                .is_some_and(|nonce| {
                    nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit())
                }))
}

/// Remember the socket independently of the grant: offline fallback and a
/// subsequent `--no-serverless` client exec still own this same private path.
pub fn use_per_run_socket() -> String {
    let owner = std::process::id();
    let socket = per_run_socket(owner);
    crate::env::set_var(RUN_OWNER_ENV, owner.to_string());
    super::set_socket_path(&socket);
    socket
}

/// F2 re-execs on the same PID on Unix. Reusing the per-PID socket would
/// reconnect to the relay, and a shared daemon may have cached an older copy
/// of this conversation. Start a fresh local agent from the saved journal.
pub fn use_local_resume_socket() {
    let owner = std::process::id();
    let nonce = uuid::Uuid::new_v4().simple();
    crate::env::set_var(RUN_OWNER_ENV, owner.to_string());
    super::set_socket_path(&format!("/tmp/jcode-local-{owner}-{nonce}.sock"));
}

/// A secondary TUI can win the spawn lock after a crash. It may have received
/// only JCODE_SOCKET, so recover the original owner from the previous daemon's
/// sidecar. A socket name or an inherited serverless grant alone proves nothing.
pub fn per_run_server_owner(socket: &Path) -> Option<u32> {
    if let Ok(value) = jcode_env::var(RUN_OWNER_ENV)
        && let Ok(owner) = value.parse::<u32>()
        && matches_run_owner(socket, owner)
    {
        return Some(owner);
    }
    if super::is_shared_socket(socket) {
        return None;
    }
    recorded_run_policy(socket, &metadata_path(socket)).and_then(|policy| policy.owner_pid)
}

fn recorded_run_policy(socket: &Path, path: &Path) -> Option<TemporaryServerPolicy> {
    match read_run_policy(socket, path) {
        Ok(policy) => policy,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            crate::logging::warn(&format!(
                "Cannot read server ownership for {}: {error}",
                socket.display()
            ));
            None
        }
    }
}

fn read_run_policy(socket: &Path, path: &Path) -> std::io::Result<Option<TemporaryServerPolicy>> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || info.len() > 64 * 1024 {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if info.uid() != jcode_sys::geteuid() || info.mode() & 0o022 != 0 {
            return Ok(None);
        }
    }
    let meta: TemporaryServerMetadata = serde_json::from_reader(file.take(64 * 1024))?;
    if meta.schema_version != 1
        || meta.scope != "temporary"
        || Path::new(&meta.socket_path) != socket
    {
        return Ok(None);
    }
    Ok(meta
        .owner_pid
        .filter(|owner| matches_run_owner(socket, *owner))
        .map(|owner| TemporaryServerPolicy {
            owner_pid: Some(owner),
            idle_timeout_secs: meta.idle_timeout_secs,
        }))
}

/// Legacy binaries exec `serve --socket` without forwarding the private
/// lifetime. Concurrent reloads overwrite the one runtime-wide marker, but
/// ordinary reloads also pass a process-local startup hint. Check its presence
/// before provider initialization consumes it. Neither hint establishes an
/// owner: only a validated sidecar for this exact private socket can do that.
pub fn restore_legacy_server_lifetime(socket: &Path) -> bool {
    if temporary_server_enabled() {
        return true;
    }
    if super::is_shared_socket(socket) {
        return false;
    }
    let reloading = jcode_env::var_os("JCODE_RELOAD_AUTH_STATUS").is_some();
    let marker = super::ReloadState::load();
    let Some(policy) =
        legacy_exec_policy(socket, &metadata_path(socket), reloading, marker.as_ref())
    else {
        return false;
    };
    configure_temporary_server(policy.owner_pid, Some(policy.idle_timeout_secs));
    true
}

fn legacy_exec_policy(
    socket: &Path,
    path: &Path,
    reloading: bool,
    marker: Option<&super::ReloadState>,
) -> Option<TemporaryServerPolicy> {
    if reloading {
        return recorded_run_policy(socket, path);
    }
    let marker = marker?;
    if marker.pid != std::process::id() || marker.phase != super::ReloadPhase::Starting {
        return None;
    }
    let Ok(started) = marker.timestamp.parse::<chrono::DateTime<chrono::Utc>>() else {
        return None;
    };
    if !(chrono::Duration::zero()..=chrono::Duration::seconds(60))
        .contains(&(chrono::Utc::now() - started))
    {
        return None;
    }
    recorded_run_policy(socket, path)
}

/// Keep the original owner and timeout explicit across both reload and
/// packaged upgrades, rather than relying on exec inheriting the env overlay.
pub(super) fn append_reexec_serve_args(cmd: &mut std::process::Command, socket: &Path) {
    cmd.arg("serve").arg("--socket").arg(socket);
    if daemon_pool::selected(socket)
        && let Ok(provider) = jcode_env::var(daemon_pool::PROVIDER_ENV)
    {
        cmd.arg("--provider").arg(provider);
    }
    if let Some(policy) = temporary_server_policy_from_env() {
        cmd.arg("--temporary-server");
        if let Some(owner) = policy.owner_pid {
            cmd.arg("--owner-pid").arg(owner.to_string());
        }
        cmd.arg("--temp-idle-timeout-secs")
            .arg(policy.idle_timeout_secs.to_string());
    }
}

pub fn configure_temporary_server(owner_pid: Option<u32>, idle_timeout_secs: Option<u64>) {
    crate::env::set_var(TEMP_SERVER_ENV, "1");
    crate::env::set_var(SERVER_SCOPE_ENV, "temporary");
    if let Some(owner_pid) = owner_pid {
        crate::env::set_var(OWNER_PID_ENV, owner_pid.to_string());
    }
    if let Some(idle_timeout_secs) = idle_timeout_secs {
        crate::env::set_var(TEMP_IDLE_SECS_ENV, idle_timeout_secs.to_string());
    }
}

pub(crate) fn temporary_server_policy_from_env() -> Option<TemporaryServerPolicy> {
    if !temporary_server_enabled() {
        return None;
    }
    let owner_pid = jcode_env::var(OWNER_PID_ENV)
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|pid| *pid > 0);
    let idle_timeout_secs = jcode_env::var(TEMP_IDLE_SECS_ENV)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or_else(|| {
            if daemon_pool::selected(&super::socket_path()) {
                super::IDLE_TIMEOUT_SECS
            } else {
                DEFAULT_TEMP_IDLE_SECS
            }
        });

    Some(TemporaryServerPolicy {
        owner_pid,
        idle_timeout_secs,
    })
}

/// True for explicit daemon lifetime markers, not a client grant or socket name.
pub fn temporary_server_enabled() -> bool {
    env_truthy(TEMP_SERVER_ENV)
        || jcode_env::var(SERVER_SCOPE_ENV)
            .ok()
            .map(|value| value.eq_ignore_ascii_case("temporary"))
            .unwrap_or(false)
}

fn env_truthy(name: &str) -> bool {
    jcode_env::var(name)
        .ok()
        .map(|value| matches!(value.as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

pub(crate) fn metadata_path(socket_path: &Path) -> PathBuf {
    let filename = socket_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("jcode.sock");
    socket_path.with_file_name(format!("{filename}.server.json"))
}

pub(crate) fn write_temporary_metadata(
    socket_path: &Path,
    debug_socket_path: &Path,
    policy: &TemporaryServerPolicy,
) -> Option<PathBuf> {
    let path = metadata_path(socket_path);
    let metadata = TemporaryServerMetadata {
        schema_version: 1,
        scope: "temporary".to_string(),
        pid: std::process::id(),
        ppid: parent_pid(),
        owner_pid: policy.owner_pid,
        started_at: chrono::Utc::now().to_rfc3339(),
        socket_path: socket_path.display().to_string(),
        debug_socket_path: debug_socket_path.display().to_string(),
        idle_timeout_secs: policy.idle_timeout_secs,
        argv: std::env::args().collect(),
    };

    // A crash during reload must leave the previous ownership witness intact,
    // never a truncated record. NamedTempFile also creates private files.
    let publish = || -> std::io::Result<()> {
        let parent = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut tmp, &metadata)?;
        tmp.persist(&path)?;
        Ok(())
    };
    match publish() {
        Ok(()) => Some(path),
        Err(error) => {
            crate::logging::warn(&format!(
                "Failed to write temporary server metadata {}: {error}",
                path.display()
            ));
            None
        }
    }
}

pub(crate) fn cleanup_temporary_metadata(socket_path: &Path) {
    let _ = std::fs::remove_file(metadata_path(socket_path));
}

/// The queue and detached-task directory are shared between daemons. Only
/// pending work for sessions still hosted here can keep this daemon alive.
fn has_pending_session_work(
    sessions: &[String],
    tasks: &crate::background::BackgroundTaskManager,
    scheduled: &[crate::ambient::ScheduledItem],
) -> bool {
    use crate::ambient::ScheduleTarget;
    scheduled.iter().any(|item| match &item.target {
        ScheduleTarget::Session { session_id } => sessions.contains(session_id),
        ScheduleTarget::Spawn { parent_session_id } => sessions.contains(parent_session_id),
        ScheduleTarget::Ambient => false,
    }) || sessions.iter().any(|id| {
        !tasks
            .persisted_detached_running_tasks_for_session(id)
            .is_empty()
    })
}

async fn pending_session_work(sessions: &super::SessionAgents) -> bool {
    let ids: Vec<_> = sessions.read().await.keys().cloned().collect();
    if ids.is_empty() {
        return false;
    }
    tokio::task::spawn_blocking(move || {
        let Ok(ambient) = crate::ambient::AmbientManager::new() else {
            return true;
        };
        has_pending_session_work(&ids, crate::background::global(), ambient.queue().items())
    })
    .await
    .unwrap_or(true)
}

fn serves_interactive_clients(socket: &Path, policy: &TemporaryServerPolicy) -> bool {
    match policy.owner_pid {
        Some(pid) => matches_run_owner(socket, pid),
        None => daemon_pool::selected(socket),
    }
}

fn temporary_shutdown_due(
    interactive: bool,
    owner_gone: bool,
    idle: Option<Duration>,
    timeout_secs: u64,
) -> bool {
    // One-shot `run --socket` workers end with the command by design. A
    // serverless TUI can have other clients and workers sharing its socket.
    (owner_gone && !interactive)
        || idle.is_some_and(|elapsed| owner_gone || elapsed.as_secs() >= timeout_secs)
}

fn reserve_temporary_shutdown(
    gate: &crate::runtime_activity::ActivityGate,
    clients: usize,
    live_worker: bool,
    delivery_pending: bool,
) -> Option<tokio::sync::OwnedRwLockWriteGuard<()>> {
    if !super::idle_monitor_should_start(clients, live_worker) || delivery_pending {
        return None;
    }
    // Turns, in-process tools and detached callbacks hold reservations on this
    // gate. Keep the idle reservation through shutdown so new work cannot race it.
    gate.try_idle()
}

/// A claimed scheduled item is already removed from durable storage, but the
/// turn that will deliver it may not have started yet. Protect that gap too.
pub(crate) async fn reserve_per_run_delivery(
    gate: &crate::runtime_activity::ActivityGate,
) -> Option<crate::runtime_activity::ActivityReservation> {
    let policy = temporary_server_policy_from_env()?;
    if !serves_interactive_clients(&super::socket_path(), &policy) {
        return None;
    }
    Some(gate.enter_global().await)
}

pub(crate) fn spawn_temporary_lifecycle_monitor(
    client_count: Arc<RwLock<usize>>,
    sessions: super::SessionAgents,
    swarm_state: super::SwarmState,
    socket_path: PathBuf,
    debug_socket_path: PathBuf,
    server_name: String,
    policy: TemporaryServerPolicy,
) {
    tokio::spawn(async move {
        let interactive = serves_interactive_clients(&socket_path, &policy);
        let mut idle_since: Option<Instant> = None;
        let mut check_interval = tokio::time::interval(Duration::from_secs(10));
        // The first tick is immediate. Give a secondary client time to attach
        // to a replacement even when the original owner has already gone.
        if interactive {
            check_interval.tick().await;
        }

        loop {
            check_interval.tick().await;

            let owner_gone = policy
                .owner_pid
                .is_some_and(|owner| owner != std::process::id() && !process_alive(owner));
            let count = *client_count.read().await;
            if count != 0 || super::has_live_headless_worker(&sessions, &swarm_state).await {
                idle_since = None;
            } else {
                idle_since.get_or_insert_with(Instant::now);
            }
            let idle = idle_since.map(|since| since.elapsed());
            if !temporary_shutdown_due(interactive, owner_gone, idle, policy.idle_timeout_secs) {
                continue;
            }
            if !interactive {
                shutdown_temporary_server(&server_name, &socket_path, &debug_socket_path).await;
            }
            if pending_session_work(&sessions).await {
                continue;
            }

            // Owner loss skips the idle timeout, never the work checks. Recheck
            // after disk I/O and keep the connection count frozen until exit.
            let clients = client_count.read().await;
            let Some(_idle) = reserve_temporary_shutdown(
                crate::runtime_activity::global(),
                *clients,
                super::has_live_headless_worker(&sessions, &swarm_state).await,
                crate::bus::Bus::global()
                    .runtime_delivery_checkpoint()
                    .is_none(),
            ) else {
                continue;
            };
            crate::logging::info(&format!(
                "Temporary server idle for {}s (owner={:?}, gone={owner_gone}). Shutting down.",
                idle.map_or(0, |elapsed| elapsed.as_secs()),
                policy.owner_pid
            ));
            shutdown_temporary_server(&server_name, &socket_path, &debug_socket_path).await;
        }
    });
}

async fn shutdown_temporary_server(
    server_name: &str,
    socket_path: &Path,
    debug_socket_path: &Path,
) -> ! {
    drain_session_saves_before_exit().await;
    let _ = crate::registry::unregister_server(server_name).await;
    crate::transport::remove_socket(socket_path);
    crate::transport::remove_socket(debug_socket_path);
    cleanup_temporary_metadata(socket_path);
    // `std::process::exit` skips `DaemonLockGuard::drop`, so clear the lock
    // this process holds. Per-run sockets would otherwise leave one stale lock
    // file behind per run.
    #[cfg(unix)]
    super::socket::cleanup_held_daemon_lock();
    // Same for the build-hash sidecar the registry publisher writes next to
    // the socket: an ephemeral server must leave nothing behind.
    let _ = std::fs::remove_file(format!("{}.hash", socket_path.display()));
    std::process::exit(TEMP_SERVER_EXIT_CODE);
}

#[cfg(unix)]
fn parent_pid() -> Option<u32> {
    let ppid = jcode_sys::getppid();
    (ppid > 0).then_some(ppid as u32)
}

#[cfg(not(unix))]
fn parent_pid() -> Option<u32> {
    None
}

#[cfg(unix)]
pub(crate) fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }

    jcode_sys::pid_exists(pid as i32)
}

/// Owner liveness on non-Unix hosts.
///
/// This used to return `true` unconditionally, which was harmless only while
/// nothing depended on it. Now that a headless `run` owns a temporary server
/// through `--owner-pid`, an always-alive answer means the owner's exit is
/// never noticed on Windows and the server lingers until the idle timeout
/// (30 minutes by default, and the timer does not even start while workers are
/// alive). Delegate to the real check the registry already uses.
///
/// Note the asymmetry with the Unix arm above: that one treats `EPERM` as
/// alive, whereas `is_process_running` reports a process it cannot open as
/// gone. For an owner we spawned ourselves, under the same user, the query
/// right is available; and erring toward "gone" only retires a temporary
/// server early, which is the safe direction for one that is supposed to be
/// ephemeral.
#[cfg(not(unix))]
pub(crate) fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }

    crate::platform::is_process_running(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        entries: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        fn capture(names: &[&'static str]) -> Self {
            // Shared process-wide lock: env vars are global, so a private
            // mutex here would race every other env-mutating test (issue #593).
            let _lock = crate::storage::lock_test_env();
            let entries = names
                .iter()
                .map(|name| (*name, jcode_env::var_os(name)))
                .collect();
            Self { _lock, entries }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (name, value) in &self.entries {
                if let Some(value) = value {
                    crate::env::set_var(name, value);
                } else {
                    crate::env::remove_var(name);
                }
            }
        }
    }

    #[test]
    fn local_resume_socket_requires_both_the_owner_and_a_fresh_nonce() {
        let _guard = EnvGuard::capture(&[RUN_OWNER_ENV, "JCODE_SOCKET"]);
        let owner = std::process::id();
        let hosted = use_per_run_socket();
        use_local_resume_socket();
        let local = super::super::socket_path();
        assert_ne!(local, Path::new(&hosted));
        assert_eq!(per_run_server_owner(&local), Some(owner));
        assert!(!matches_run_owner(&local, owner + 1));
        assert!(!matches_run_owner(
            Path::new("/tmp/jcode-local-42-shared.sock"),
            42
        ));
        use_local_resume_socket();
        assert_ne!(local, super::super::socket_path());
    }

    #[test]
    fn temporary_policy_requires_explicit_marker() {
        let _guard = EnvGuard::capture(&[TEMP_SERVER_ENV, SERVER_SCOPE_ENV, OWNER_PID_ENV]);
        crate::env::remove_var(TEMP_SERVER_ENV);
        crate::env::remove_var(SERVER_SCOPE_ENV);
        crate::env::set_var(OWNER_PID_ENV, "123");

        assert_eq!(temporary_server_policy_from_env(), None);
    }

    #[test]
    fn temporary_policy_reads_owner_and_timeout() {
        let _guard = EnvGuard::capture(&[
            TEMP_SERVER_ENV,
            SERVER_SCOPE_ENV,
            OWNER_PID_ENV,
            TEMP_IDLE_SECS_ENV,
        ]);
        crate::env::set_var(SERVER_SCOPE_ENV, "temporary");
        crate::env::set_var(OWNER_PID_ENV, "123");
        crate::env::set_var(TEMP_IDLE_SECS_ENV, "42");

        assert_eq!(
            temporary_server_policy_from_env(),
            Some(TemporaryServerPolicy {
                owner_pid: Some(123),
                idle_timeout_secs: 42,
            })
        );
    }

    #[test]
    fn temporary_metadata_path_is_socket_scoped() {
        assert_eq!(
            metadata_path(Path::new("/tmp/example/jcode.sock")),
            PathBuf::from("/tmp/example/jcode.sock.server.json")
        );
    }

    #[test]
    fn per_run_secondary_client_needs_matching_temporary_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let file = tempfile::NamedTempFile::new_in(temp.path()).unwrap();
        let socket = PathBuf::from(per_run_socket(4321));
        let mut meta = TemporaryServerMetadata {
            schema_version: 1,
            scope: "temporary".into(),
            pid: 9876,
            ppid: Some(4321),
            owner_pid: Some(4321),
            started_at: chrono::Utc::now().to_rfc3339(),
            socket_path: socket.display().to_string(),
            debug_socket_path: String::new(),
            idle_timeout_secs: 42,
            argv: vec!["jcode".into(), "serve".into()],
        };
        let recorded = |path: &Path, meta: &TemporaryServerMetadata| {
            std::fs::write(file.path(), serde_json::to_vec(meta).unwrap()).unwrap();
            read_run_policy(path, file.path())
                .unwrap()
                .and_then(|policy| policy.owner_pid)
        };
        assert_eq!(recorded(&socket, &meta), Some(4321));
        let mut marker = crate::server::ReloadState {
            request_id: "packaged_upgrade_test".into(),
            hash: "packaged".into(),
            pid: std::process::id(),
            phase: crate::server::ReloadPhase::Starting,
            timestamp: chrono::Utc::now().to_rfc3339(),
            detail: None,
        };
        let legacy = |state: &crate::server::ReloadState| {
            legacy_exec_policy(&socket, file.path(), false, Some(state))
        };
        assert_eq!(
            legacy(&marker),
            Some(TemporaryServerPolicy {
                owner_pid: Some(4321),
                idle_timeout_secs: 42
            })
        );
        marker.pid = 0;
        assert_eq!(legacy(&marker), None);
        // Another daemon won the shared marker race. The exec hint survives
        // and the socket sidecar still identifies the original client.
        assert_eq!(
            legacy_exec_policy(&socket, file.path(), true, Some(&marker))
                .unwrap()
                .owner_pid,
            Some(4321)
        );
        assert_eq!(legacy_exec_policy(&socket, file.path(), false, None), None);
        assert_eq!(
            legacy_exec_policy(Path::new("/tmp/custom.sock"), file.path(), true, None),
            None
        );
        marker.pid = std::process::id();
        marker.phase = crate::server::ReloadPhase::SocketReady;
        assert_eq!(legacy(&marker), None);
        marker.phase = crate::server::ReloadPhase::Starting;
        marker.timestamp = (chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339();
        assert_eq!(legacy(&marker), None);
        assert_eq!(recorded(Path::new(&per_run_socket(9876)), &meta), None);
        meta.scope = "shared".into();
        assert_eq!(recorded(&socket, &meta), None);
        meta.scope = "temporary".into();
        meta.owner_pid = Some(5555);
        assert_eq!(recorded(&socket, &meta), None);
        meta.socket_path = "/tmp/custom.sock".into();
        assert_eq!(recorded(Path::new(&meta.socket_path), &meta), None);
    }

    #[test]
    fn per_run_metadata_replaces_previous_record_without_backup_files() {
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().join("private.sock");
        for owner_pid in [Some(123), Some(456)] {
            let policy = TemporaryServerPolicy {
                owner_pid,
                idle_timeout_secs: 30,
            };
            let file = write_temporary_metadata(&socket, &temp.path().join("debug.sock"), &policy)
                .unwrap();
            let meta: TemporaryServerMetadata =
                serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
            assert_eq!(meta.owner_pid, owner_pid);
        }
        cleanup_temporary_metadata(&socket);
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn per_run_reexec_forwards_only_explicit_temporary_policy() {
        let names = [
            TEMP_SERVER_ENV,
            SERVER_SCOPE_ENV,
            OWNER_PID_ENV,
            TEMP_IDLE_SECS_ENV,
        ];
        let _guard = EnvGuard::capture(&names);
        for key in names {
            crate::env::remove_var(key);
        }
        let args = || {
            let mut command = std::process::Command::new("jcode");
            append_reexec_serve_args(&mut command, Path::new("/tmp/private.sock"));
            command
                .get_args()
                .map(|s| s.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(args(), ["serve", "--socket", "/tmp/private.sock"]);
        configure_temporary_server(Some(123), Some(42));
        assert_eq!(
            args(),
            [
                "serve",
                "--socket",
                "/tmp/private.sock",
                "--temporary-server",
                "--owner-pid",
                "123",
                "--temp-idle-timeout-secs",
                "42"
            ]
        );
    }

    #[test]
    fn pool_reexec_and_delivery_use_ownerless_interactive_lifetime() {
        let _guard = EnvGuard::capture(&[
            TEMP_SERVER_ENV,
            SERVER_SCOPE_ENV,
            OWNER_PID_ENV,
            TEMP_IDLE_SECS_ENV,
            "JCODE_SOCKET",
            "JCODE_SERVERLESS_POOL_SOCKET",
            daemon_pool::PROVIDER_ENV,
        ]);
        let socket = Path::new("/tmp/jcode-sl-0123456789abcdef0123456789abcdef.sock");
        crate::env::set_var("JCODE_SOCKET", socket);
        crate::env::set_var("JCODE_SERVERLESS_POOL_SOCKET", socket);
        crate::env::set_var(daemon_pool::PROVIDER_ENV, "ollama");
        crate::env::remove_var(OWNER_PID_ENV);
        crate::env::remove_var(TEMP_IDLE_SECS_ENV);
        configure_temporary_server(None, None);
        let policy = temporary_server_policy_from_env().unwrap();
        assert_eq!(policy.idle_timeout_secs, super::super::IDLE_TIMEOUT_SECS);
        assert_eq!(policy.owner_pid, None);
        assert!(serves_interactive_clients(socket, &policy));
        assert!(!serves_interactive_clients(
            Path::new("custom.sock"),
            &policy
        ));

        let mut cmd = std::process::Command::new("jcode");
        append_reexec_serve_args(&mut cmd, socket);
        let args: Vec<_> = cmd.get_args().map(|v| v.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "serve",
                "--socket",
                socket.to_str().unwrap(),
                "--provider",
                "ollama",
                "--temporary-server",
                "--temp-idle-timeout-secs",
                "300"
            ]
        );
        let gate = crate::runtime_activity::ActivityGate::default();
        let delivery = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(reserve_per_run_delivery(&gate))
            .unwrap();
        assert!(reserve_temporary_shutdown(&gate, 0, false, false).is_none());
        drop(delivery);
        assert!(reserve_temporary_shutdown(&gate, 0, false, false).is_some());
    }

    #[test]
    fn per_run_owner_loss_skips_timeout_but_never_skips_idle_check() {
        assert!(!temporary_shutdown_due(true, true, None, 30));
        assert!(temporary_shutdown_due(true, true, Some(Duration::ZERO), 30));
        assert!(!temporary_shutdown_due(
            true,
            false,
            Some(Duration::from_secs(29)),
            30
        ));
        assert!(temporary_shutdown_due(
            true,
            false,
            Some(Duration::from_secs(30)),
            30
        ));
        assert!(
            temporary_shutdown_due(false, true, None, 30),
            "one-shot run is command-scoped"
        );
    }

    #[test]
    fn per_run_owner_exit_must_wait_for_clients_workers_and_detached_activity() {
        let gate = crate::runtime_activity::ActivityGate::default();
        let idle = || reserve_temporary_shutdown(&gate, 0, false, false);
        assert!(reserve_temporary_shutdown(&gate, 1, false, false).is_none());
        assert!(reserve_temporary_shutdown(&gate, 0, true, false).is_none());
        assert!(reserve_temporary_shutdown(&gate, 0, false, true).is_none());
        let turn = gate.try_enter_session("turn").unwrap();
        let callback = gate.try_enter_global().unwrap();
        assert!(idle().is_none());
        drop(turn);
        assert!(idle().is_none());
        drop(callback);
        let _shutdown = idle().expect("private daemon should now retire");
        assert!(gate.try_enter_session("late turn").is_err());
    }

    #[test]
    fn per_run_schedule_claim_prevents_shutdown_until_delivered() {
        let _guard = EnvGuard::capture(&[
            TEMP_SERVER_ENV,
            SERVER_SCOPE_ENV,
            OWNER_PID_ENV,
            "JCODE_SOCKET",
        ]);
        configure_temporary_server(Some(4321), None);
        let gate = crate::runtime_activity::ActivityGate::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            crate::env::set_var("JCODE_SOCKET", "/tmp/custom.sock");
            assert!(reserve_per_run_delivery(&gate).await.is_none());
            crate::env::set_var("JCODE_SOCKET", per_run_socket(4321));
            let delivery = reserve_per_run_delivery(&gate).await.unwrap();
            assert!(reserve_temporary_shutdown(&gate, 0, false, false).is_none());
            drop(delivery);
            let shutdown = reserve_temporary_shutdown(&gate, 0, false, false).unwrap();
            let claim = reserve_per_run_delivery(&gate);
            tokio::pin!(claim);
            assert!(futures::poll!(&mut claim).is_pending());
            drop(shutdown);
            assert!(claim.await.is_some());
        });
    }

    #[tokio::test]
    async fn per_run_pending_work_does_not_pin_unrelated_servers() {
        use crate::ambient::{Priority, ScheduleTarget, ScheduledItem};
        let temp = tempfile::tempdir().unwrap();
        let manager =
            crate::background::BackgroundTaskManager::with_output_dir(temp.path().to_owned());
        let sessions = ["attached".to_string()];
        let scheduled = ScheduledItem {
            id: "reminder".into(),
            scheduled_for: chrono::Utc::now() + chrono::Duration::hours(1),
            context: String::new(),
            priority: Priority::Normal,
            target: ScheduleTarget::Session {
                session_id: "attached".into(),
            },
            created_by_session: "elsewhere".into(),
            created_at: chrono::Utc::now(),
            working_dir: None,
            task_description: None,
            relevant_files: vec![],
            git_branch: None,
            additional_context: None,
        };
        assert!(has_pending_session_work(
            &sessions,
            &manager,
            std::slice::from_ref(&scheduled)
        ));
        assert!(!has_pending_session_work(
            &["elsewhere".into()],
            &manager,
            &[scheduled]
        ));
        let task = manager.reserve_task_info();
        manager
            .register_detached_task(
                &task,
                "test",
                None,
                "attached",
                std::process::id(),
                &chrono::Utc::now().to_rfc3339(),
                false,
                false,
            )
            .await;
        assert!(has_pending_session_work(&sessions, &manager, &[]));
        assert!(!has_pending_session_work(
            &["elsewhere".into()],
            &manager,
            &[]
        ));
    }

    #[cfg(unix)]
    #[test]
    fn current_process_is_alive() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(0));
    }

    /// The non-Unix `process_alive` arm delegates to `is_process_running`, and
    /// that arm only compiles in CI. Exercise the helper itself here so a wrong
    /// path or signature cannot reach Windows unnoticed.
    ///
    /// Pid 0 is deliberately not asserted against the helper: on Unix
    /// `kill(0, 0)` signals the caller's whole process group and reports
    /// "alive", which is why `process_alive` screens pid 0 out before calling
    /// it rather than trusting it.
    #[test]
    fn platform_process_running_detects_this_process() {
        assert!(crate::platform::is_process_running(std::process::id()));
    }
}
