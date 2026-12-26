//! Runtime startup and private jcode instances.
//!
//! [`ensure_runtime`] attaches applications to the user's shared runtime.
//! [`launch_instance`] instead creates an isolated runtime directory and state
//! home which the returned owner tears down on drop.

use crate::errors::{Error, ErrorKind, Result};
#[cfg(unix)]
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(unix)]
#[path = "launch_upgrade.rs"]
mod shared_upgrade;

const CREDENTIAL_FILES: &[&str] = &[
    "auth.json",
    "openai-auth.json",
    "antigravity_oauth.json",
    "gemini_oauth.json",
    "google_oauth.json",
    "google_credentials.json",
    "config.toml",
];

const EXTERNAL_CREDENTIAL_FILES: &[&str] = &[
    ".claude/.credentials.json",
    ".codex/auth.json",
    ".gemini/oauth_creds.json",
    ".cursor/auth.json",
    ".config/cursor/auth.json",
    "AppData/Roaming/Cursor/auth.json",
    ".config/Cursor/User/globalStorage/state.vscdb",
    ".config/cursor/User/globalStorage/state.vscdb",
    "Library/Application Support/Cursor/User/globalStorage/state.vscdb",
    "Library/Application Support/cursor/User/globalStorage/state.vscdb",
    "AppData/Roaming/Cursor/User/globalStorage/state.vscdb",
    "AppData/Roaming/cursor/User/globalStorage/state.vscdb",
    ".config/github-copilot/hosts.json",
    ".config/github-copilot/apps.json",
    ".copilot/config.json",
    ".hermes/auth.json",
    ".pi/agent/auth.json",
    ".openclaw/agent/auth.json",
    ".openclaw/credentials/oauth.json",
    ".local/share/opencode/auth.json",
];

/// Operator ownership mode for autonomous wake requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WakeMode {
    #[default]
    Internal,
    External,
}

impl WakeMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::External => "external",
        }
    }
}

/// Options for starting a private jcode instance.
pub struct LaunchOptions {
    /// State directory for the instance. A temporary, drop-cleaned directory is
    /// used when omitted; an explicit directory is persistent.
    pub jcode_home: Option<PathBuf>,
    /// Working directory inherited by sessions created in the instance.
    pub working_dir: Option<PathBuf>,
    /// Share the user's provider login files. Enabled by default.
    pub inherit_logins: bool,
    /// jcode executable. Defaults to `jcode` on `$PATH`.
    pub binary: Option<PathBuf>,
    /// Extra environment variables for the private instance.
    pub env: HashMap<OsString, OsString>,
    /// Default model for spawned swarm workers, unless overridden per spawn.
    /// `inherit` defaults to the coordinator's model and auth route.
    /// This is applied as the operator-level
    /// `JCODE_SWARM_MODEL` override and takes precedence over `env`.
    pub swarm_model: Option<String>,
    /// Who executes autonomous wake requests. Applied as the operator-level
    /// `JCODE_WAKE_MODE` override and takes precedence over `env`.
    pub wake_mode: Option<WakeMode>,
    /// How long to wait for the API socket to accept connections.
    pub startup_timeout: Duration,
    /// Forward the bridge's stderr instead of capturing it for startup errors.
    pub inherit_stderr: bool,
    /// Maximum time spent removing a temporary home which is still being
    /// written by background work.
    pub cleanup_timeout: Duration,
    /// Client identity used by [`crate::JcodeClient::launch`].
    pub client_name: String,
    /// Request timeout used by [`crate::JcodeClient::launch`].
    pub request_timeout: Option<Duration>,
    /// Socket override used only by [`ensure_runtime`]. Kept here for backwards
    /// compatibility with the original shared-runtime launcher.
    pub api_socket: Option<PathBuf>,
    /// Shared-runtime startup timeout used only by [`ensure_runtime`].
    ///
    /// This retains the original Rust SDK field while `startup_timeout` matches
    /// private-instance launch terminology.
    pub start_timeout: Duration,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            jcode_home: None,
            working_dir: None,
            inherit_logins: true,
            binary: None,
            env: HashMap::new(),
            swarm_model: None,
            wake_mode: None,
            startup_timeout: Duration::from_secs(30),
            inherit_stderr: false,
            cleanup_timeout: Duration::from_secs(30),
            client_name: concat!("jcode-sdk-rs/", env!("CARGO_PKG_VERSION")).to_string(),
            request_timeout: Some(Duration::from_secs(30)),
            api_socket: None,
            start_timeout: Duration::from_secs(30),
        }
    }
}

/// A running private instance. Dropping it stops both bridge and daemon, then
/// removes an SDK-created temporary home. Caller-supplied homes are preserved.
pub struct LaunchedInstance {
    pub socket_path: PathBuf,
    pub jcode_home: PathBuf,
    runtime_dir: PathBuf,
    child: Mutex<Option<Child>>,
    ephemeral: bool,
    cleanup_timeout: Duration,
    stopped: AtomicBool,
}

impl LaunchedInstance {
    fn shutdown(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }

        stop_instance_daemon(&self.jcode_home, &self.runtime_dir);
        if let Ok(mut slot) = self.child.lock()
            && let Some(mut child) = slot.take()
        {
            terminate_child(&mut child);
        }
        if self.ephemeral {
            remove_ephemeral_home(&self.jcode_home, self.cleanup_timeout);
        }
    }
}

impl Drop for LaunchedInstance {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Start an isolated daemon and API bridge and return once its socket accepts.
/// The instance runs the launching binary and never auto-updates, so it stays on that jcode version.
pub fn launch_instance(options: &LaunchOptions) -> Result<LaunchedInstance> {
    let ephemeral = options.jcode_home.is_none();
    let jcode_home = match &options.jcode_home {
        Some(path) => {
            fs::create_dir_all(path).map_err(launch_io)?;
            path.clone()
        }
        None => tempfile::Builder::new()
            .prefix("jcode-sdk-instance-")
            .tempdir()
            .map_err(launch_io)?
            .keep(),
    };
    set_owner_only_dir(&jcode_home)?;

    let runtime_dir = jcode_home.join("run");
    fs::create_dir_all(&runtime_dir).map_err(launch_io)?;
    set_owner_only_dir(&runtime_dir)?;
    let socket_path = runtime_dir.join("jcode-api.sock");
    for stale in [
        "jcode-api.sock",
        "jcode.sock",
        "jcode-debug.sock",
        "jcode.sock.hash",
    ] {
        let _ = fs::remove_file(runtime_dir.join(stale));
    }

    let cleanup_on_error = || {
        if ephemeral {
            remove_ephemeral_home(&jcode_home, Duration::ZERO);
        }
    };
    if options.inherit_logins
        && let Err(error) = inherit_credentials(&user_jcode_home(), &jcode_home)
    {
        cleanup_on_error();
        return Err(error);
    }

    // A caller-supplied home may already register a daemon for this runtime
    // directory. Record it so a failed launch never stops a daemon it did not start.
    let registered_before = registered_daemon_pid(&jcode_home, &runtime_dir);

    let binary = options
        .binary
        .clone()
        .unwrap_or_else(|| PathBuf::from("jcode"));
    let mut command = jcode_env::command(&binary);
    crate::process::no_console_window(&mut command);
    command
        // `--no-update` turns off the bridge's own background update check, which
        // also runs for source builds.
        .args([
            OsStr::new("--no-update"),
            OsStr::new("api-bridge"),
            OsStr::new("--api-socket"),
        ])
        .arg(&socket_path)
        .current_dir(
            options
                .working_dir
                .as_deref()
                .unwrap_or_else(|| Path::new(".")),
        )
        .env("JCODE_HOME", &jcode_home)
        .env("JCODE_RUNTIME_DIR", &runtime_dir)
        .env("JCODE_API_SOCKET", &socket_path)
        .env("JCODE_SOCKET", runtime_dir.join("jcode.sock"))
        // An empty private home always looks out of date, so the release updater
        // would replace and restart the runtime mid-session: the client's turn fails
        // and the restarted server is orphaned. The variable is inherited by every
        // jcode process the instance spawns (argv is not), so it keeps the release
        // auto-installer off in those too. The shared runtime still updates.
        .env("JCODE_NO_AUTO_UPDATE", "1")
        .envs(options.env.iter())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(if options.inherit_stderr {
            Stdio::inherit()
        } else {
            Stdio::piped()
        });
    if let Some(swarm_model) = options.swarm_model.as_deref() {
        command.env("JCODE_SWARM_MODEL", swarm_model);
    }
    if let Some(wake_mode) = options.wake_mode {
        command.env("JCODE_WAKE_MODE", wake_mode.as_str());
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(cause) => {
            cleanup_on_error();
            let message = if cause.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "could not run `{}`: jcode is not installed, or not on PATH. Install it from https://jcode.sh, or pass `binary` with its full path.",
                    binary.display()
                )
            } else {
                format!("could not run `{}`: {cause}", binary.display())
            };
            return Err(Error::new(ErrorKind::JcodeNotFound, message));
        }
    };
    let stderr = std::sync::Arc::new(Mutex::new(String::new()));
    let mut stderr_reader = child.stderr.take().map(|mut pipe| {
        let stderr = std::sync::Arc::clone(&stderr);
        std::thread::spawn(move || {
            let mut chunk = [0_u8; 1024];
            while let Ok(count) = pipe.read(&mut chunk) {
                if count == 0 {
                    break;
                }
                if let Ok(mut captured) = stderr.lock() {
                    captured.push_str(&String::from_utf8_lossy(&chunk[..count]));
                    if captured.len() > 4000 {
                        let mut keep_from = captured.len() - 4000;
                        while !captured.is_char_boundary(keep_from) {
                            keep_from += 1;
                        }
                        captured.drain(..keep_from);
                    }
                }
            }
        })
    });

    let deadline = Instant::now() + options.startup_timeout;
    while Instant::now() < deadline {
        if socket_accepts(&socket_path) {
            return Ok(LaunchedInstance {
                socket_path,
                jcode_home,
                runtime_dir,
                child: Mutex::new(Some(child)),
                ephemeral,
                cleanup_timeout: options.cleanup_timeout,
                stopped: AtomicBool::new(false),
            });
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // The daemon is a separate process the bridge spawned, so the bridge
                // exiting does not stop it. Stop it before joining stderr: a daemon
                // that inherited the pipe would keep the reader blocked.
                stop_daemon_started_by_failed_launch(&jcode_home, &runtime_dir, registered_before);
                if let Some(reader) = stderr_reader.take() {
                    let _ = reader.join();
                }
                let stderr = stderr.lock().map(|value| value.clone()).unwrap_or_default();
                cleanup_on_error();
                return Err(Error::new(
                    ErrorKind::StartupFailed,
                    format!(
                        "jcode exited during startup ({status}){}",
                        stderr_suffix(&stderr)
                    ),
                ));
            }
            Ok(None) => {}
            Err(cause) => {
                stop_daemon_started_by_failed_launch(&jcode_home, &runtime_dir, registered_before);
                terminate_child(&mut child);
                cleanup_on_error();
                return Err(Error::new(ErrorKind::StartupFailed, cause.to_string()));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    stop_daemon_started_by_failed_launch(&jcode_home, &runtime_dir, registered_before);
    terminate_child(&mut child);
    if let Some(reader) = stderr_reader.take() {
        let _ = reader.join();
    }
    let stderr = stderr.lock().map(|value| value.clone()).unwrap_or_default();
    cleanup_on_error();
    Err(Error::new(
        ErrorKind::StartupTimeout,
        format!(
            "jcode did not create its API socket at {} within {:?}{}",
            socket_path.display(),
            options.startup_timeout,
            stderr_suffix(&stderr)
        ),
    ))
}

/// Resolve the user's normal jcode home before a private instance overrides it.
pub fn user_jcode_home() -> PathBuf {
    jcode_env::var_os("JCODE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".jcode"))
}

#[path = "launch_credential_links.rs"]
mod credential_links;
pub use credential_links::inherit_credentials;
/// Progress while a shared runtime comes up.
pub type Progress<'a> = dyn Fn(&str) + 'a;

/// Whether anything is listening on a socket path.
pub fn socket_accepts(path: &Path) -> bool {
    #[cfg(unix)]
    {
        unix_socket_accepts(path)
    }
    #[cfg(not(unix))]
    {
        jcode_transport::is_socket_path(path)
    }
}

#[cfg(unix)]
fn unix_socket_accepts(path: &Path) -> bool {
    if !jcode_transport::is_socket_path(path) {
        return false;
    }
    let Ok(addr) = socket2::SockAddr::unix(path) else {
        return false;
    };
    let Ok(socket) = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)
    else {
        return false;
    };
    // `jcode_transport::is_socket_path` only checks `path.exists()` on Unix,
    // which treats stale socket files left behind after an idle shutdown or
    // crash as live listeners. Probe with a bounded connect instead, while
    // treating EAGAIN / WouldBlock (full listen backlog) as live to match
    // Windows ERROR_PIPE_BUSY.
    match socket.connect_timeout(&addr, Duration::from_millis(200)) {
        Ok(()) => true,
        Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
    }
}

/// Locate a sibling executable next to our own, falling back to `$PATH`.
fn sibling_exe(name: &str) -> PathBuf {
    sibling_exe_next_to(std::env::current_exe().ok().as_deref(), name)
}

fn sibling_exe_next_to(current: Option<&Path>, name: &str) -> PathBuf {
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    current
        .and_then(|exe| exe.parent().map(|dir| dir.join(&name)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn check_menubar(binary: &Path) -> std::io::Result<std::process::ExitStatus> {
    jcode_env::command(binary)
        .args(["--no-selfdev", "--no-update", "menubar", "--ensure"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
}

/// Start the user's shared daemon and API bridge if necessary.
pub fn ensure_runtime(options: &LaunchOptions, progress: &Progress<'_>) -> Result<()> {
    let api = options
        .api_socket
        .clone()
        .unwrap_or_else(jcode_harness_api::api_socket_path);
    let jcode = options
        .binary
        .clone()
        .unwrap_or_else(|| sibling_exe("jcode"));
    let legacy = jcode_harness_api::legacy_socket_path();
    ensure_runtime_with_sockets(options, &api, &legacy, &jcode, progress)
}

fn ensure_runtime_with_sockets(
    options: &LaunchOptions,
    api: &Path,
    legacy: &Path,
    jcode: &Path,
    progress: &Progress<'_>,
) -> Result<()> {
    // A custom API socket may be a forwarded remote endpoint. Only the normal
    // local shared runtime can be offered our explicit packaged companion. A
    // PATH fallback is intentionally not an upgrade candidate.
    #[cfg(unix)]
    if shared_upgrade::is_local_shared(api, legacy, jcode) && socket_accepts(legacy) {
        // A new `serve` starts the session counter, but a warm daemon may
        // outlive it. Let the packaged companion check the same opt-outs and
        // singleton as cold startup, once per host, off the connection path.
        #[cfg(target_os = "macos")]
        if options.binary.is_some() {
            static CHECK_MENUBAR: std::sync::Once = std::sync::Once::new();
            CHECK_MENUBAR.call_once(|| {
                let binary = jcode.to_path_buf();
                if let Err(error) = std::thread::Builder::new()
                    .name("jcode-menubar-check".into())
                    .spawn(move || match check_menubar(&binary) {
                        Ok(status) if status.success() => (),
                        Ok(status) => eprintln!("jcode SDK menubar check exited with {status}"),
                        Err(error) => eprintln!("jcode SDK could not check the menubar: {error}"),
                    })
                {
                    progress(&format!("Could not start the menubar check: {error}"));
                }
            });
        }
        shared_upgrade::offer(legacy, jcode, options.start_timeout, progress);
    }
    if socket_accepts(api) {
        return Ok(());
    }
    if !socket_accepts(legacy) {
        progress("starting jcode runtime...");
        spawn_detached(jcode, &["serve"]).map_err(|error| {
            Error::new(
                ErrorKind::LaunchFailed,
                format!("could not start the jcode runtime: {error}"),
            )
        })?;
        wait_for_socket(legacy, "jcode runtime", options.start_timeout)?;
    }
    progress("starting harness API bridge...");
    let standalone_bridge = sibling_exe("jcode-harness-api-bridge");
    let (bridge, bridge_args) = shared_bridge_launch(
        jcode,
        &standalone_bridge,
        options.binary.is_some(),
        CLI_SERVES_API_BRIDGE,
    );
    spawn_detached(bridge, bridge_args).map_err(|error| {
        Error::new(
            ErrorKind::LaunchFailed,
            format!("could not start the harness API bridge: {error}"),
        )
    })?;
    wait_for_socket(api, "harness API bridge", options.start_timeout)
}

/// Whether the `jcode` CLI on this platform has the `api-bridge` subcommand.
/// It is compiled for Unix only, so elsewhere `jcode api-bridge` exits on an
/// unknown subcommand and no API socket ever appears.
const CLI_SERVES_API_BRIDGE: bool = cfg!(unix);

/// Keep the bridge aligned with the selected runtime. An old standalone left
/// beside Desktop must not silently disable newer routing and identity support.
/// Standalone-only bundles remain supported when no CLI companion was selected.
///
/// Where the CLI cannot serve the bridge (Windows), the packaged standalone is
/// the only bridge there is, so it wins whenever it exists. Preferring the CLI
/// there left Desktop waiting for a socket that nothing was going to create.
fn shared_bridge_launch<'a>(
    jcode: &'a Path,
    standalone: &'a Path,
    explicit_runtime: bool,
    cli_serves_bridge: bool,
) -> (&'a Path, &'static [&'static str]) {
    if !cli_serves_bridge && standalone.is_file() {
        return (standalone, &[]);
    }
    if explicit_runtime || jcode.is_file() || !standalone.is_file() {
        (jcode, &["api-bridge"])
    } else {
        (standalone, &[])
    }
}

fn spawn_detached(program: &Path, args: &[&str]) -> std::io::Result<()> {
    let mut command = jcode_env::command(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // A GUI host (Jcode Desktop) has no console to share, so each
    // console-subsystem child would open its own window. CREATE_NO_WINDOW
    // gives the daemon a hidden console its own children inherit, and a new
    // process group keeps the host's Ctrl+C or exit from reaching it.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | crate::process::CREATE_NO_WINDOW);
    }
    command.spawn().map(drop)
}

/// Block until `path` accepts connections, or the timeout expires.
pub fn wait_for_socket(path: &Path, what: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    // Runtime startup normally takes only a few milliseconds after the first
    // failed dial. A fixed 100ms sleep therefore imposed almost exactly 100ms
    // of artificial latency on every cold desktop launch. Start aggressively,
    // then back off so a genuinely broken runtime still costs little CPU while
    // we wait for the diagnostic timeout.
    let mut retry_delay = Duration::from_millis(2);
    const MAX_RETRY_DELAY: Duration = Duration::from_millis(25);
    while Instant::now() < deadline {
        if socket_accepts(path) {
            return Ok(());
        }
        std::thread::sleep(retry_delay.min(deadline.saturating_duration_since(Instant::now())));
        retry_delay = (retry_delay * 2).min(MAX_RETRY_DELAY);
    }
    Err(Error::new(
        ErrorKind::LaunchFailed,
        format!("timed out waiting for the {what} at {}", path.display()),
    ))
}

#[cfg(unix)]
fn read_daemon_pid(home: &Path, runtime_dir: &Path) -> Option<i32> {
    let raw = fs::read(home.join("servers.json")).ok()?;
    let registry: Value = serde_json::from_slice(&raw).ok()?;
    let socket = runtime_dir.join("jcode.sock");
    registry.as_object()?.values().find_map(|entry| {
        let entry = entry.as_object()?;
        if Path::new(entry.get("socket")?.as_str()?) != socket {
            return None;
        }
        let pid = i32::try_from(entry.get("pid")?.as_i64()?).ok()?;
        (pid > 1).then_some(pid)
    })
}

#[cfg(unix)]
fn stop_instance_daemon(home: &Path, runtime_dir: &Path) {
    if let Some(pid) = read_daemon_pid(home, runtime_dir) {
        stop_daemon_pid(pid);
    }
}

/// Pid of a daemon already registered for this runtime directory before the
/// launch started. A failed launch must not stop that daemon.
#[cfg(unix)]
fn registered_daemon_pid(home: &Path, runtime_dir: &Path) -> Option<i32> {
    read_daemon_pid(home, runtime_dir)
}

/// Stop the daemon a failed launch registered. A daemon that was already
/// registered before the launch belongs to someone else and is left alone.
#[cfg(unix)]
fn stop_daemon_started_by_failed_launch(
    home: &Path,
    runtime_dir: &Path,
    registered_before: Option<i32>,
) {
    if let Some(pid) = read_daemon_pid(home, runtime_dir)
        && Some(pid) != registered_before
    {
        stop_daemon_pid(pid);
    }
}

#[cfg(unix)]
fn stop_daemon_pid(pid: i32) {
    signal_process_group(pid, libc::SIGTERM);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !process_exists(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    signal_process_group(pid, libc::SIGKILL);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && process_exists(pid) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(not(unix))]
fn registered_daemon_pid(_home: &Path, _runtime_dir: &Path) -> Option<i32> {
    None
}

#[cfg(not(unix))]
fn stop_daemon_started_by_failed_launch(
    _home: &Path,
    _runtime_dir: &Path,
    _registered_before: Option<i32>,
) {
}

#[cfg(not(unix))]
fn stop_instance_daemon(_home: &Path, _runtime_dir: &Path) {}

#[cfg(unix)]
fn signal_process_group(pid: i32, signal: i32) {
    if jcode_sys::kill_group(pid, signal).is_err()
        && let Err(error) = jcode_sys::kill(pid, signal)
        && error.raw_os_error() != Some(libc::ESRCH)
    {
        eprintln!("jcode SDK could not signal the daemon: {error}");
    }
}

#[cfg(unix)]
fn process_exists(pid: i32) -> bool {
    // Signal 0 only probes whether the numeric pid exists.
    jcode_sys::kill(pid, 0).is_ok()
}

#[cfg(unix)]
fn terminate_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    // The child id came from `std::process::Child` and is live here.
    if let Err(error) = jcode_sys::kill(child.id() as i32, libc::SIGTERM)
        && error.raw_os_error() != Some(libc::ESRCH)
    {
        eprintln!("jcode SDK could not terminate the bridge gracefully: {error}");
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(not(unix))]
fn terminate_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    // std's Windows Child::kill uses TerminateProcess. There is no portable
    // graceful signal equivalent, so terminate immediately and reap it.
    let _ = child.kill();
    let _ = child.wait();
}

fn remove_ephemeral_home(home: &Path, timeout: Duration) {
    let Some(name) = home.file_name().and_then(OsStr::to_str) else {
        return;
    };
    if home.parent() != Some(std::env::temp_dir().as_path())
        || !name.starts_with("jcode-sdk-instance-")
    {
        return;
    }
    let deadline = Instant::now() + timeout;
    loop {
        let _ = fs::remove_dir_all(home);
        if !home.exists() || Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn stderr_suffix(stderr: &str) -> String {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!(":\n{trimmed}")
    }
}

fn home_dir() -> PathBuf {
    jcode_env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Resolve the user's platform jcode config directory.
pub fn user_app_config_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home_dir().join("Library/Application Support/jcode")
    }
    #[cfg(target_os = "windows")]
    {
        jcode_env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData/Roaming"))
            .join("jcode")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        jcode_env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".config"))
            .join("jcode")
    }
}

#[cfg(unix)]
fn set_owner_only_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(launch_io)
}

#[cfg(unix)]
fn set_owner_only_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(launch_io)
}

#[cfg(not(unix))]
fn set_owner_only_dir(_path: &Path) -> Result<()> {
    // Windows access is controlled by inherited ACLs. std does not expose an
    // owner-only ACL operation, and marking a path read-only is not equivalent.
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only_file(_path: &Path) -> Result<()> {
    Ok(())
}

fn launch_io(error: std::io::Error) -> Error {
    Error::new(ErrorKind::LaunchFailed, error.to_string())
}

#[cfg(test)]
mod executable_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn menubar_check_uses_the_packaged_companion_in_probe_mode() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("Jcode Desktop.app/Contents/MacOS/jcode");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.args\"\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(check_menubar(&binary).unwrap().success());
        assert_eq!(
            fs::read_to_string(binary.with_extension("args")).unwrap(),
            "--no-selfdev\n--no-update\nmenubar\n--ensure\n"
        );
    }

    #[test]
    fn selected_runtime_bridge_wins_over_stale_standalone() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("jcode");
        let standalone = root.path().join("jcode-harness-api-bridge");
        fs::write(&standalone, b"obsolete bridge").unwrap();
        // An explicit command can also be a bare name resolved through PATH.
        assert_eq!(
            shared_bridge_launch(&runtime, &standalone, true, true),
            (runtime.as_path(), &["api-bridge"][..])
        );
        fs::write(&runtime, b"current runtime").unwrap();
        assert_eq!(
            shared_bridge_launch(&runtime, &standalone, false, true),
            (runtime.as_path(), &["api-bridge"][..])
        );
    }

    /// Regression: Desktop 0.6.6-beta.12 on Windows launched `jcode.exe
    /// api-bridge`, a subcommand that build does not have, and timed out
    /// waiting for the API pipe with the working standalone bridge beside it.
    #[test]
    fn standalone_bridge_is_used_where_the_cli_cannot_serve_one() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("jcode");
        let standalone = root.path().join("jcode-harness-api-bridge");
        fs::write(&runtime, b"runtime without api-bridge").unwrap();
        fs::write(&standalone, b"packaged bridge").unwrap();
        for explicit_runtime in [true, false] {
            assert_eq!(
                shared_bridge_launch(&runtime, &standalone, explicit_runtime, false),
                (standalone.as_path(), &[][..])
            );
        }
        // With no standalone packaged there is nothing better to try.
        fs::remove_file(&standalone).unwrap();
        assert_eq!(
            shared_bridge_launch(&runtime, &standalone, true, false),
            (runtime.as_path(), &["api-bridge"][..])
        );
    }

    #[test]
    fn standalone_only_bundle_and_path_runtime_remain_supported() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("jcode");
        let standalone = root.path().join("jcode-harness-api-bridge");
        assert_eq!(
            shared_bridge_launch(&runtime, &standalone, false, true),
            (runtime.as_path(), &["api-bridge"][..])
        );
        fs::write(&standalone, b"standalone-only bundle").unwrap();
        assert_eq!(
            shared_bridge_launch(&runtime, &standalone, false, true),
            (standalone.as_path(), &[][..])
        );
    }

    #[test]
    fn sibling_executable_uses_platform_suffix_in_bundle_with_spaces() {
        let root = tempfile::tempdir().unwrap();
        let bundle = root.path().join("Jcode package with spaces 雪");
        fs::create_dir(&bundle).unwrap();
        let current = bundle.join(format!("jcode-desktop{}", std::env::consts::EXE_SUFFIX));
        for name in ["jcode", "jcode-harness-api-bridge"] {
            let companion = bundle.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            fs::write(&companion, b"test executable").unwrap();
            assert_eq!(sibling_exe_next_to(Some(&current), name), companion);
        }
    }

    #[test]
    fn sibling_executable_fallback_uses_platform_suffix() {
        let root = tempfile::tempdir().unwrap();
        let current = root.path().join("jcode-desktop");
        for name in ["jcode", "jcode-harness-api-bridge"] {
            let expected = PathBuf::from(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            assert_eq!(sibling_exe_next_to(None, name), expected);
            assert_eq!(sibling_exe_next_to(Some(&current), name), expected);
            fs::create_dir(root.path().join(&expected)).unwrap();
            assert_eq!(sibling_exe_next_to(Some(&current), name), expected);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn swarm_model_reaches_runtime_and_overrides_generic_environment() {
        use std::os::unix::fs::PermissionsExt;

        let sandbox = tempfile::tempdir().expect("sandbox");
        let binary = sandbox.path().join("capture-env");
        let captured = sandbox.path().join("swarm-model.txt");
        fs::write(
            &binary,
            "#!/bin/sh\nprintf '%s' \"$JCODE_SWARM_MODEL\" > \"$CAPTURE_PATH\"\nexit 1\n",
        )
        .expect("write fake runtime");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
            .expect("make fake runtime executable");

        let mut options = LaunchOptions {
            jcode_home: Some(sandbox.path().join("instance")),
            inherit_logins: false,
            binary: Some(binary),
            swarm_model: Some("inherit".to_string()),
            startup_timeout: Duration::from_secs(2),
            ..LaunchOptions::default()
        };
        options.env.insert(
            OsString::from("CAPTURE_PATH"),
            captured.as_os_str().to_owned(),
        );
        options.env.insert(
            OsString::from("JCODE_SWARM_MODEL"),
            OsString::from("unwanted-model"),
        );

        assert!(
            launch_instance(&options).is_err(),
            "fake runtime should fail startup"
        );
        assert_eq!(
            fs::read_to_string(captured).expect("captured model"),
            "inherit"
        );
    }

    #[cfg(unix)]
    #[test]
    fn wake_mode_reaches_runtime_and_overrides_generic_environment() {
        use std::os::unix::fs::PermissionsExt;

        let sandbox = tempfile::tempdir().expect("sandbox");
        let binary = sandbox.path().join("capture-env");
        let captured = sandbox.path().join("wake-mode.txt");
        fs::write(
            &binary,
            "#!/bin/sh\nprintf '%s' \"$JCODE_WAKE_MODE\" > \"$CAPTURE_PATH\"\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let mut options = LaunchOptions {
            jcode_home: Some(sandbox.path().join("instance")),
            inherit_logins: false,
            binary: Some(binary),
            wake_mode: Some(WakeMode::External),
            startup_timeout: Duration::from_secs(2),
            ..LaunchOptions::default()
        };
        options
            .env
            .insert("CAPTURE_PATH".into(), captured.as_os_str().to_owned());
        options
            .env
            .insert("JCODE_WAKE_MODE".into(), "internal".into());
        assert!(launch_instance(&options).is_err());
        assert_eq!(fs::read_to_string(captured).unwrap(), "external");
    }

    #[cfg(unix)]
    #[test]
    fn private_instances_disable_auto_update() {
        use std::os::unix::fs::PermissionsExt;

        let sandbox = tempfile::tempdir().expect("sandbox");
        let binary = sandbox.path().join("capture-env");
        let captured = sandbox.path().join("auto-update.txt");
        fs::write(
            &binary,
            "#!/bin/sh\nprintf '%s|%s' \"${JCODE_NO_AUTO_UPDATE-unset}\" \"$*\" > \"$CAPTURE_PATH\"\nexit 1\n",
        )
        .expect("write fake runtime");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
            .expect("make fake runtime executable");

        let mut options = LaunchOptions {
            jcode_home: Some(sandbox.path().join("instance")),
            inherit_logins: false,
            binary: Some(binary),
            startup_timeout: Duration::from_secs(2),
            ..LaunchOptions::default()
        };
        options.env.insert(
            OsString::from("CAPTURE_PATH"),
            captured.as_os_str().to_owned(),
        );

        assert!(
            launch_instance(&options).is_err(),
            "fake runtime should fail startup"
        );
        assert_eq!(
            fs::read_to_string(captured).expect("captured bridge invocation"),
            format!(
                "1|--no-update api-bridge --api-socket {}",
                sandbox.path().join("instance/run/jcode-api.sock").display()
            )
        );
    }

    #[test]
    fn dropping_an_ephemeral_instance_stops_its_bridge_and_removes_its_home() {
        let home = tempfile::Builder::new()
            .prefix("jcode-sdk-instance-")
            .tempdir()
            .expect("temp home")
            .keep();
        let runtime_dir = home.join("run");
        fs::create_dir(&runtime_dir).expect("runtime dir");
        let child = jcode_env::command("sleep")
            .arg("30")
            .spawn()
            .expect("sleep child");
        let pid = child.id() as i32;
        let instance = LaunchedInstance {
            socket_path: runtime_dir.join("jcode-api.sock"),
            jcode_home: home.clone(),
            runtime_dir,
            child: Mutex::new(Some(child)),
            ephemeral: true,
            cleanup_timeout: Duration::ZERO,
            stopped: AtomicBool::new(false),
        };

        drop(instance);

        assert!(!process_exists(pid), "owned bridge process survived Drop");
        assert!(!home.exists(), "ephemeral instance home survived Drop");
    }

    /// A daemon owned by the test. Its reaper thread reaps the child as soon as it
    /// exits, so a stopped daemon is never left as a zombie that still answers
    /// `kill(pid, 0)`. The reaper runs on its own thread because `launch_instance`
    /// stops daemons synchronously, before it returns to the test.
    struct StandInDaemon {
        pid: i32,
        exited: std::sync::mpsc::Receiver<()>,
    }

    impl StandInDaemon {
        fn spawn() -> Self {
            let mut child = jcode_env::command("sleep")
                .arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("stand-in daemon");
            let pid = child.id() as i32;
            let (exited_tx, exited) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    match child.try_wait() {
                        Ok(None) if Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Ok(Some(_)) => break,
                        // Never leak the stand-in, even when nothing stopped it.
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                    }
                }
                let _ = exited_tx.send(());
            });
            Self { pid, exited }
        }

        fn is_running(&self) -> bool {
            matches!(
                self.exited.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            )
        }

        fn wait_for_exit(&self, timeout: Duration) -> bool {
            self.exited.recv_timeout(timeout).is_ok()
        }
    }

    impl Drop for StandInDaemon {
        fn drop(&mut self) {
            if self.is_running() {
                // The reaper has not reaped the child yet, so this pid still names it.
                let _ = jcode_sys::kill(self.pid, libc::SIGKILL);
            }
        }
    }

    /// Registers the stand-in daemon for this runtime, as a real bridge's daemon would.
    const REGISTER_DAEMON: &str = r#"printf '{"x":{"socket":"%s","pid":%s}}' "$JCODE_RUNTIME_DIR/jcode.sock" "$DAEMON_PID" > "$JCODE_HOME/servers.json""#;

    /// Launch a fake `jcode` whose body is `script`; `DAEMON_PID` names `daemon`.
    fn launch_with_fake_runtime(
        sandbox: &Path,
        script: &str,
        daemon: &StandInDaemon,
        jcode_home: Option<PathBuf>,
        startup_timeout: Duration,
    ) -> Result<LaunchedInstance> {
        use std::os::unix::fs::PermissionsExt;

        let binary = sandbox.join("fake-jcode");
        fs::write(&binary, format!("#!/bin/sh\n{script}\n")).expect("write fake runtime");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
            .expect("make fake runtime executable");
        let mut options = LaunchOptions {
            jcode_home,
            inherit_logins: false,
            binary: Some(binary),
            startup_timeout,
            ..LaunchOptions::default()
        };
        options.env.insert(
            OsString::from("DAEMON_PID"),
            OsString::from(daemon.pid.to_string()),
        );
        launch_instance(&options)
    }

    #[test]
    fn failed_startup_stops_daemon_when_jcode_exits() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let daemon = StandInDaemon::spawn();
        let error = launch_with_fake_runtime(
            sandbox.path(),
            &format!("{REGISTER_DAEMON}\nexit 1"),
            &daemon,
            None,
            Duration::from_secs(5),
        )
        .err()
        .expect("a runtime that exits should fail startup");
        assert_eq!(error.kind, ErrorKind::StartupFailed);
        assert!(
            daemon.wait_for_exit(Duration::from_secs(2)),
            "daemon registered by the failed runtime survived startup failure"
        );
    }

    #[test]
    fn failed_startup_stops_daemon_when_socket_never_appears() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let daemon = StandInDaemon::spawn();
        let error = launch_with_fake_runtime(
            sandbox.path(),
            &format!("{REGISTER_DAEMON}\nexec sleep 30"),
            &daemon,
            None,
            Duration::from_secs(2),
        )
        .err()
        .expect("a runtime without an API socket should time out");
        assert_eq!(error.kind, ErrorKind::StartupTimeout);
        assert!(
            daemon.wait_for_exit(Duration::from_secs(2)),
            "daemon registered by the timed-out runtime survived startup failure"
        );
    }

    #[test]
    fn failed_startup_leaves_a_daemon_registered_before_the_launch_running() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let home = sandbox.path().join("instance");
        let runtime_dir = home.join("run");
        fs::create_dir_all(&runtime_dir).expect("runtime dir");
        let daemon = StandInDaemon::spawn();
        // A caller-supplied home can already register a daemon from an earlier run.
        let registry = serde_json::json!({
            "x": {
                "socket": runtime_dir.join("jcode.sock").display().to_string(),
                "pid": daemon.pid,
            }
        });
        fs::write(home.join("servers.json"), registry.to_string()).expect("registry");
        let error = launch_with_fake_runtime(
            sandbox.path(),
            "exit 1",
            &daemon,
            Some(home),
            Duration::from_secs(5),
        )
        .err()
        .expect("a runtime that exits should fail startup");
        assert_eq!(error.kind, ErrorKind::StartupFailed);
        assert!(
            daemon.is_running(),
            "failed launch stopped a daemon it did not start"
        );
    }

    /// Create a real Unix socket inode on disk with no listener.
    ///
    /// Binding without calling `listen` avoids a macOS parallel-test race where
    /// another test's `fork`/`spawn` inherits a `UnixListener` fd in the window
    /// before `FD_CLOEXEC` is set and keeps the socket listening after `drop`.
    fn create_stale_unix_socket(path: &Path) {
        let addr = socket2::SockAddr::unix(path).expect("unix sockaddr");
        let socket = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)
            .expect("create unix socket");
        socket.bind(&addr).expect("bind stale unix socket");
        drop(socket);
        assert!(path.exists(), "stale socket file should remain on disk");
    }

    #[test]
    fn socket_accepts_distinguishes_live_listener_from_stale_socket_file() {
        use crate::diagnostics::SocketState;
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().expect("tempdir");
        let missing_path = dir.path().join("missing.sock");
        assert!(!socket_accepts(&missing_path));
        assert_eq!(SocketState::probe(&missing_path), SocketState::Gone);

        // Regular files must not look like listening sockets.
        let file_path = dir.path().join("regular.sock");
        fs::write(&file_path, b"not a socket").expect("write regular file");
        assert!(!socket_accepts(&file_path));

        // A stale socket inode left on disk with no listener must be rejected.
        let stale_path = dir.path().join("stale.sock");
        create_stale_unix_socket(&stale_path);
        assert!(!socket_accepts(&stale_path));
        assert_eq!(SocketState::probe(&stale_path), SocketState::Gone);

        // A live listener must be detected.
        let live_path = dir.path().join("live.sock");
        let _listener = UnixListener::bind(&live_path).expect("bind listener");
        assert!(socket_accepts(&live_path));
        assert_eq!(SocketState::probe(&live_path), SocketState::Listening);
    }

    #[test]
    fn wait_for_socket_ignores_stale_socket_until_listener_binds() {
        use std::os::unix::net::UnixListener;
        use std::sync::Arc;

        let dir = tempfile::tempdir().expect("tempdir");
        let socket_path = dir.path().join("jcode-api.sock");
        create_stale_unix_socket(&socket_path);

        let err = wait_for_socket(&socket_path, "test socket", Duration::from_millis(40))
            .expect_err("stale socket must not satisfy wait_for_socket");
        assert_eq!(err.kind, ErrorKind::LaunchFailed);

        let bound = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let bound_worker = bound.clone();
        let done_worker = done.clone();
        let path_worker = socket_path.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            fs::remove_file(&path_worker).expect("remove stale socket");
            let listener = UnixListener::bind(&path_worker).expect("bind replacement listener");
            bound_worker.store(true, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done_worker.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(listener);
        });

        let result = wait_for_socket(&socket_path, "test socket", Duration::from_secs(2));
        done.store(true, Ordering::Release);
        handle.join().expect("listener thread");
        result.expect("wait_for_socket should succeed once a live listener binds");
        assert!(bound.load(Ordering::Acquire));
    }

    #[test]
    fn launch_instance_does_not_accept_stale_socket_during_startup() {
        use std::sync::Arc;

        let sandbox = tempfile::tempdir().expect("sandbox");
        let home = sandbox.path().join("instance");
        let runtime_dir = home.join("run");
        fs::create_dir_all(&runtime_dir).expect("runtime dir");
        let socket_path = runtime_dir.join("jcode-api.sock");
        let started_flag = sandbox.path().join("runtime.started");

        // `launch_instance` removes any preexisting socket file before spawning
        // the bridge. Create the stale socket only after the fake runtime has
        // started, while it stays alive, so the launcher's poll loop actually
        // observes a stale socket inode on disk.
        let stale_created = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let stale_created_worker = stale_created.clone();
        let done_worker = done.clone();
        let started_flag_worker = started_flag.clone();
        let socket_path_worker = socket_path.clone();
        let worker = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done_worker.load(Ordering::Acquire) && Instant::now() < deadline {
                if started_flag_worker.exists() {
                    create_stale_unix_socket(&socket_path_worker);
                    stale_created_worker.store(true, Ordering::Release);
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        let daemon = StandInDaemon::spawn();
        let script = format!("touch '{}'\nexec sleep 30", started_flag.display());
        let error = launch_with_fake_runtime(
            sandbox.path(),
            &script,
            &daemon,
            Some(home),
            Duration::from_secs(2),
        )
        .err()
        .expect("stale api socket must not make launch_instance report success");
        done.store(true, Ordering::Release);
        worker.join().expect("worker");

        assert!(
            stale_created.load(Ordering::Acquire),
            "worker should have created the stale socket during startup"
        );
        assert!(
            socket_path.exists(),
            "stale socket should still exist when startup times out"
        );
        assert_eq!(error.kind, ErrorKind::StartupTimeout);
    }

    #[test]
    fn ensure_runtime_spawns_daemon_and_bridge_over_stale_sockets() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().expect("tempdir");
        let legacy = dir.path().join("jcode.sock");
        let api = dir.path().join("jcode-api.sock");
        create_stale_unix_socket(&legacy);
        create_stale_unix_socket(&api);

        let log = dir.path().join("invocations.log");
        let fake_jcode = dir.path().join("jcode");
        fs::write(
            &fake_jcode,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ntouch '{}/'\"$1.started\"\n",
                log.display(),
                dir.path().display()
            ),
        )
        .expect("write fake jcode");
        fs::set_permissions(&fake_jcode, fs::Permissions::from_mode(0o700))
            .expect("chmod fake jcode");

        let serve_flag = dir.path().join("serve.started");
        let bridge_flag = dir.path().join("api-bridge.started");
        let legacy_worker = legacy.clone();
        let api_worker = api.clone();
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let done_worker = done.clone();
        let worker = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut _legacy_listener = None;
            let mut _api_listener = None;
            while !done_worker.load(Ordering::Acquire) && Instant::now() < deadline {
                if _legacy_listener.is_none() && serve_flag.exists() {
                    let _ = fs::remove_file(&legacy_worker);
                    _legacy_listener =
                        Some(UnixListener::bind(&legacy_worker).expect("bind live legacy"));
                }
                if _api_listener.is_none() && bridge_flag.exists() {
                    let _ = fs::remove_file(&api_worker);
                    _api_listener = Some(UnixListener::bind(&api_worker).expect("bind live api"));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        let options = LaunchOptions {
            binary: Some(fake_jcode),
            start_timeout: Duration::from_secs(3),
            ..LaunchOptions::default()
        };
        let result = ensure_runtime_with_sockets(
            &options,
            &api,
            &legacy,
            options.binary.as_deref().unwrap(),
            &|_| {},
        );
        done.store(true, Ordering::Release);
        worker.join().expect("worker");

        result.expect("ensure_runtime should respawn daemon and bridge when sockets are stale");
        let invocations = fs::read_to_string(&log).expect("read invocations");
        let lines: Vec<&str> = invocations.lines().collect();
        assert_eq!(lines, vec!["serve", "api-bridge"]);
    }
}
