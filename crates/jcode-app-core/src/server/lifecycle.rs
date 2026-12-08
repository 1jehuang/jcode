use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

const TEMP_SERVER_ENV: &str = "JCODE_TEMP_SERVER";
const SERVER_SCOPE_ENV: &str = "JCODE_SERVER_SCOPE";
const OWNER_PID_ENV: &str = "JCODE_SERVER_OWNER_PID";
const TEMP_IDLE_SECS_ENV: &str = "JCODE_TEMP_SERVER_IDLE_SECS";
const DEFAULT_TEMP_IDLE_SECS: u64 = 30 * 60;
const TEMP_SERVER_EXIT_CODE: i32 = super::EXIT_IDLE_TIMEOUT;

/// Wait (bounded) for an in-flight session save before the process exits.
/// Exiting between a checkpoint's snapshot write and journal delete used to
/// duplicate history on the next load (#1632).
pub(crate) async fn drain_session_saves_before_exit() {
    crate::logging::info("Server received SIGTERM, shutting down gracefully");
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
        .unwrap_or(DEFAULT_TEMP_IDLE_SECS);

    Some(TemporaryServerPolicy {
        owner_pid,
        idle_timeout_secs,
    })
}

pub(crate) fn temporary_server_enabled() -> bool {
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

    if let Some(parent) = path.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        crate::logging::warn(&format!(
            "Failed to create temporary server metadata directory {}: {}",
            parent.display(),
            error
        ));
        return None;
    }

    match serde_json::to_vec_pretty(&metadata)
        .ok()
        .and_then(|bytes| std::fs::write(&path, bytes).ok().map(|_| ()))
    {
        Some(()) => Some(path),
        None => {
            crate::logging::warn(&format!(
                "Failed to write temporary server metadata {}",
                path.display()
            ));
            None
        }
    }
}

pub(crate) fn cleanup_temporary_metadata(socket_path: &Path) {
    let _ = std::fs::remove_file(metadata_path(socket_path));
}

pub(crate) fn spawn_temporary_lifecycle_monitor(
    client_count: Arc<RwLock<usize>>,
    sessions: super::SessionAgents,
    swarm_state: super::SwarmState,
    socket_path: PathBuf,
    debug_socket_path: PathBuf,
    server_id: String,
    policy: TemporaryServerPolicy,
) {
    tokio::spawn(async move {
        let mut idle_since: Option<Instant> = None;
        let mut check_interval = tokio::time::interval(Duration::from_secs(10));

        loop {
            check_interval.tick().await;

            if let Some(owner_pid) = policy.owner_pid
                && owner_pid != std::process::id()
                && !process_alive(owner_pid)
            {
                crate::logging::info(&format!(
                    "Temporary server owner pid {} is gone. Shutting down.",
                    owner_pid
                ));
                shutdown_temporary_server(&server_id, &socket_path, &debug_socket_path).await;
            }

            let count = *client_count.read().await;
            let has_live_headless_worker =
                super::has_live_headless_worker(&sessions, &swarm_state).await;
            if super::idle_monitor_should_start(count, has_live_headless_worker) {
                if idle_since.is_none() {
                    idle_since = Some(Instant::now());
                    crate::logging::info(&format!(
                        "Temporary server has no clients. It will exit after {} seconds idle.",
                        policy.idle_timeout_secs
                    ));
                }

                if let Some(since) = idle_since
                    && since.elapsed().as_secs() >= policy.idle_timeout_secs
                {
                    crate::logging::info(&format!(
                        "Temporary server idle for {} seconds. Shutting down.",
                        since.elapsed().as_secs()
                    ));
                    shutdown_temporary_server(&server_id, &socket_path, &debug_socket_path).await;
                }
            } else {
                if idle_since.is_some() {
                    crate::logging::info(
                        "Temporary server client connected. Idle timer cancelled.",
                    );
                }
                idle_since = None;
            }
        }
    });
}

async fn shutdown_temporary_server(
    server_id: &str,
    socket_path: &Path,
    debug_socket_path: &Path,
) -> ! {
    let _ = crate::registry::unregister_server(server_id).await;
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
    #[cfg(unix)]
    #[tokio::test]
    async fn temporary_shutdown_unregisters_only_its_immutable_id() {
        const CHILD: &str = "JCODE_TEST_TEMP_SHUTDOWN";
        const TEST: &str =
            "server::lifecycle::tests::temporary_shutdown_unregisters_only_its_immutable_id";
        if jcode_env::var(CHILD).is_ok() {
            let server = super::super::Server::new_with_name(
                Arc::new(super::super::tests::StreamingMockProvider::default()),
                Some("shared".into()),
            );
            let primary = server.build_registry_info();
            let mut secondary = primary.clone();
            secondary.id = "server_secondary".into();
            secondary.socket = primary.socket.with_file_name("secondary.sock");
            crate::registry::register_server(primary.clone())
                .await
                .unwrap();
            crate::registry::register_server(secondary).await.unwrap();
            shutdown_temporary_server(&primary.id, &primary.socket, &primary.debug_socket).await;
        }
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("tmp")).unwrap();
        let output = jcode_env::tokio_command(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD, "1")
            .env("JCODE_HOME", root.path().join("home"))
            .env("JCODE_RUNTIME_DIR", root.path())
            .env("JCODE_SOCKET", root.path().join("jcode.sock"))
            .env("TMPDIR", root.path().join("tmp"))
            .env("JCODE_TEST_SESSION", "1")
            .output()
            .await
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(TEMP_SERVER_EXIT_CODE),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let registry: crate::registry::ServerRegistry =
            serde_json::from_slice(&std::fs::read(root.path().join("home/servers.json")).unwrap())
                .unwrap();
        assert_eq!(registry.servers.len(), 1);
        assert_eq!(
            registry.find_by_name("shared").unwrap().id,
            "server_secondary"
        );
    }
}
