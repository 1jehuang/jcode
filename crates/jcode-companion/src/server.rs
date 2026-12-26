//! Socket server and request handlers.

use crate::lid_override::LidOverride;
use anyhow::{Context, Result};
use jcode_base::companion_client::{
    CompanionRequest, CompanionResponse, PROTOCOL_VERSION, socket_path,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// The server re-reports activity every few seconds while a turn runs. If the
/// reports stop (server crashed or was killed), release the lid override
/// rather than holding it until the companion exits.
const POWER_LEASE: Duration = Duration::from_secs(30);
const BRIDGE_UPDATE_INTERVAL: Duration = Duration::from_secs(60 * 60);
const MAX_REQUEST_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct CompanionOptions {
    pub socket: PathBuf,
    /// Run the global push-to-talk listener (Linux).
    pub voice: bool,
    /// Periodically update an installed browser bridge.
    pub browser_updates: bool,
    /// Live waveform in the focused Jcode CLI during push-to-talk.
    pub voice_waveform: bool,
    /// Desktop notifications for push-to-talk state.
    pub voice_notifications: bool,
    /// Bare Fn hold talks to the always-on Jarvis session.
    pub jarvis_fn_key: bool,
    /// `"fn"` or `"rightshift"`.
    pub jarvis_key: String,
    /// Fn opens an always-on Jarvis when none is running.
    pub jarvis_fn_launch: bool,
    /// Handle `open` / `reveal` requests.
    pub open: bool,
    /// Handle `spawn_terminal` requests.
    pub spawn_terminal: bool,
    /// Handle `power_activity` (lid override).
    pub lid: bool,
}

impl CompanionOptions {
    /// Options from `[companion]` in the config file.
    pub fn from_config() -> Self {
        let config = &jcode_base::config::config().companion;
        Self {
            socket: socket_path(),
            voice: config.voice,
            browser_updates: config.browser_updates,
            voice_waveform: config.voice_waveform,
            voice_notifications: config.voice_notifications,
            jarvis_fn_key: config.jarvis_fn_key,
            jarvis_key: config.jarvis_key.clone(),
            jarvis_fn_launch: config.jarvis_fn_launch,
            open: config.open,
            spawn_terminal: config.spawn_terminal,
            lid: config.lid,
        }
    }

    /// Capabilities advertised in `status` for these options.
    pub fn capabilities(&self) -> Vec<String> {
        let mut capabilities = Vec::new();
        if self.open {
            capabilities.push("open".to_string());
            capabilities.push("reveal".to_string());
        }
        if self.spawn_terminal {
            capabilities.push("spawn_terminal".to_string());
        }
        if self.lid && cfg!(any(target_os = "macos", windows)) {
            capabilities.push("lid".to_string());
        }
        if self.voice && cfg!(target_os = "linux") {
            capabilities.push("voice".to_string());
        }
        capabilities
    }
}

impl Default for CompanionOptions {
    fn default() -> Self {
        Self {
            socket: socket_path(),
            voice: true,
            browser_updates: true,
            voice_waveform: true,
            voice_notifications: true,
            jarvis_fn_key: false,
            jarvis_key: "fn".to_string(),
            jarvis_fn_launch: true,
            open: true,
            spawn_terminal: true,
            lid: true,
        }
    }
}

type TerminalLauncher =
    dyn Fn(jcode_base::terminal_launch::TerminalCommand, PathBuf) -> Result<bool> + Send + Sync;

/// Shared state for request handlers.
pub struct Companion {
    lid: Mutex<LidState>,
    capabilities: Vec<String>,
    terminal_launcher: Arc<TerminalLauncher>,
}

struct LidState {
    lid: Option<LidOverride>,
    active_until: Option<Instant>,
}

impl Companion {
    fn new(capabilities: Vec<String>) -> Self {
        // A disabled lid feature must never touch the OS setting.
        let mut lid = if capabilities.iter().any(|c| c == "lid") {
            LidOverride::for_current_platform()
        } else {
            None
        };
        // Repair settings a crashed earlier owner left behind.
        if let Some(lid) = lid.as_mut() {
            lid.recover_stale();
        }
        Self {
            lid: Mutex::new(LidState {
                lid,
                active_until: None,
            }),
            capabilities,
            terminal_launcher: Arc::new(|command, cwd| {
                jcode_base::terminal_launch::spawn_command_in_new_terminal(&command, &cwd)
            }),
        }
    }

    fn has(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }

    pub async fn handle(&self, request: CompanionRequest) -> CompanionResponse {
        // Disabled features answer as an error, so clients use their local
        // fallback (open, terminals) or skip the effect (lid).
        let required = match &request {
            CompanionRequest::Status => None,
            CompanionRequest::Open { .. } => Some("open"),
            CompanionRequest::Reveal { .. } => Some("reveal"),
            CompanionRequest::SpawnTerminal { .. }
            | CompanionRequest::SpawnTerminalWithRuntime { .. } => Some("spawn_terminal"),
            CompanionRequest::PowerActivity { .. } => {
                if cfg!(any(target_os = "macos", windows)) {
                    Some("lid")
                } else {
                    None
                }
            }
        };
        if let Some(capability) = required
            && !self.has(capability)
        {
            return CompanionResponse::error(format!(
                "{capability} {}",
                jcode_base::companion_client::DISABLED_SUFFIX
            ));
        }
        match request {
            CompanionRequest::Status => CompanionResponse {
                ok: true,
                message: format!("jcode companion {}", env!("CARGO_PKG_VERSION")),
                protocol: PROTOCOL_VERSION,
                capabilities: self.capabilities.clone(),
            },
            CompanionRequest::Open { target } => match open(&target).await {
                Ok(backend) => CompanionResponse::ok(backend),
                Err(error) => CompanionResponse::error(format!("{error:#}")),
            },
            CompanionRequest::Reveal { path } => {
                let kind = jcode_desktop_open::LocalTargetKind::of(&path);
                match jcode_desktop_open::reveal_target(&path, kind).await {
                    Ok((backend, _)) => CompanionResponse::ok(backend),
                    Err(error) => CompanionResponse::error(format!("{error:#}")),
                }
            }
            request @ (CompanionRequest::SpawnTerminal { .. }
            | CompanionRequest::SpawnTerminalWithRuntime { .. }) => {
                match terminal_command_from_request(request) {
                    Some((command, cwd)) => self.launch_terminal(command, cwd).await,
                    None => {
                        CompanionResponse::error("spawn request did not carry a launchable command")
                    }
                }
            }
            CompanionRequest::PowerActivity { active } => {
                self.set_power_active(active, Instant::now());
                CompanionResponse::ok(if active { "engaged" } else { "released" })
            }
        }
    }

    async fn launch_terminal(
        &self,
        command: jcode_base::terminal_launch::TerminalCommand,
        cwd: PathBuf,
    ) -> CompanionResponse {
        let terminal_launcher = self.terminal_launcher.clone();
        let spawn = tokio::task::spawn_blocking(move || terminal_launcher(command, cwd)).await;
        match spawn {
            Ok(Ok(true)) => CompanionResponse::ok("terminal"),
            Ok(Ok(false)) => CompanionResponse::error("no terminal emulator found"),
            Ok(Err(error)) => CompanionResponse::error(format!("{error:#}")),
            Err(error) => CompanionResponse::error(error.to_string()),
        }
    }

    fn set_power_active(&self, active: bool, now: Instant) {
        let mut state = self.lid.lock().unwrap_or_else(|p| p.into_inner());
        state.active_until = active.then(|| now + POWER_LEASE);
        if let Some(lid) = state.lid.as_mut() {
            lid.set_active(active);
        }
    }

    /// Release the override once the server stops renewing its lease.
    fn expire_power_lease(&self, now: Instant) {
        let mut state = self.lid.lock().unwrap_or_else(|p| p.into_inner());
        if state.active_until.is_some_and(|until| now >= until) {
            state.active_until = None;
            if let Some(lid) = state.lid.as_mut() {
                lid.set_active(false);
            }
            jcode_base::logging::info("companion: power lease expired, lid override released");
        }
    }

    fn release_power(&self) {
        let mut state = self.lid.lock().unwrap_or_else(|p| p.into_inner());
        state.active_until = None;
        if let Some(lid) = state.lid.as_mut() {
            lid.set_active(false);
        }
    }
}

async fn open(target: &str) -> Result<String> {
    let target = jcode_desktop_open::Target::parse(target)?;
    jcode_desktop_open::open_target(&target).await
}

fn terminal_command_from_parts(
    mut command: jcode_base::terminal_launch::TerminalCommand,
    title: Option<String>,
    kind: Option<String>,
    session_id: Option<String>,
    env: Vec<(String, String)>,
) -> jcode_base::terminal_launch::TerminalCommand {
    if let Some(title) = title {
        command = command.title(title);
    }
    if let Some(kind) = kind {
        command = command.kind(kind);
    }
    if let Some(session_id) = session_id {
        command = command.session_id(session_id);
    }
    for (key, value) in env {
        command = command.spawn_env(key, value);
    }
    command
}

fn terminal_command_from_request(
    request: CompanionRequest,
) -> Option<(jcode_base::terminal_launch::TerminalCommand, PathBuf)> {
    match request {
        CompanionRequest::SpawnTerminal {
            program,
            args,
            cwd,
            title,
            kind,
            session_id,
            env,
            client_terminal_env,
        } => Some((
            terminal_command_from_parts(
                jcode_base::terminal_launch::TerminalCommand::new(program, args)
                    .client_terminal_env(client_terminal_env),
                title,
                kind,
                session_id,
                env,
            ),
            cwd,
        )),
        CompanionRequest::SpawnTerminalWithRuntime {
            program,
            args,
            cwd,
            title,
            kind,
            session_id,
            env,
            client_terminal_env,
            runtime_env,
            fresh_spawn,
        } => Some((
            terminal_command_from_parts(
                {
                    let command = jcode_base::terminal_launch::TerminalCommand::new(program, args)
                        .client_terminal_env(client_terminal_env)
                        .runtime_env(runtime_env);
                    if fresh_spawn {
                        command.fresh_spawn()
                    } else {
                        command
                    }
                },
                title,
                kind,
                session_id,
                env,
            ),
            cwd,
        )),
        _ => None,
    }
}

struct Binding {
    listener: jcode_transport::Listener,
    #[cfg(unix)]
    identity: (u64, u64),
}

/// Serialize check/unlink and bind/identify across concurrent companions. The
/// lock is advisory, held only while changing the entry, never while serving.
#[cfg(unix)]
fn lock_socket_dir(path: &Path) -> Result<std::fs::File> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let lock = std::fs::File::open(dir)?;
    lock.try_lock().context("companion socket directory busy")?;
    Ok(lock)
}

/// The listener fd and its filesystem entry can have different inodes. Track
/// the entry itself, without following a symlink installed in its place.
#[cfg(unix)]
fn socket_identity(path: &Path) -> std::io::Result<Option<(u64, u64)>> {
    use std::io::ErrorKind;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta
            .file_type()
            .is_socket()
            .then_some((meta.dev(), meta.ino()))),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Run until SIGTERM/SIGINT or the Unix socket is removed or replaced.
pub async fn run(options: CompanionOptions) -> Result<()> {
    // Terminal spawns from this process must use the local launcher, never
    // loop back into the companion socket.
    jcode_base::env::set_var("JCODE_COMPANION", "1");

    let binding = bind(&options.socket)?;
    #[cfg(unix)]
    let listener = &binding.listener;
    // Windows named-pipe acceptance replaces the listening pipe instance.
    #[cfg(windows)]
    let mut listener = binding.listener;
    let capabilities = options.capabilities();
    let companion = Arc::new(Companion::new(capabilities));
    jcode_base::logging::info(&format!(
        "companion: listening on {}",
        options.socket.display()
    ));
    eprintln!("jcode companion listening on {}", options.socket.display());

    #[cfg(target_os = "linux")]
    if options.voice {
        crate::voice::spawn(crate::voice::VoiceIndicators {
            notifications: options.voice_notifications,
            waveform: options.voice_waveform,
            jarvis_fn_key: options.jarvis_fn_key,
            jarvis_key: crate::voice::jarvis_key_code(&options.jarvis_key),
            jarvis_fn_launch: options.jarvis_fn_launch,
        });
    }
    if options.browser_updates {
        tokio::spawn(browser_bridge_updates());
    }
    let maintenance = async {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tick.tick().await;
            companion.expire_power_lease(Instant::now());
            // Unlinking a Unix socket leaves accept() waiting forever. Only
            // exit on confirmed loss, not a transient error reading metadata.
            #[cfg(unix)]
            if socket_identity(&options.socket)
                .is_ok_and(|current| current != Some(binding.identity))
            {
                break;
            }
        }
    };

    let accept = {
        let companion = companion.clone();
        async move {
            loop {
                let (stream, _) = accept_with_retry(async || listener.accept().await).await;
                let companion = companion.clone();
                tokio::spawn(async move {
                    if let Err(error) = serve(stream, &companion).await {
                        jcode_base::logging::warn(&format!("companion: connection: {error:#}"));
                    }
                });
            }
            #[allow(unreachable_code)]
            Ok::<(), anyhow::Error>(())
        }
    };

    let result = tokio::select! {
        result = accept => result,
        result = shutdown_signal() => result,
        _ = maintenance => Ok(()),
    };
    companion.release_power();
    // A signal can win the race with the next tick.
    #[cfg(unix)]
    if let Ok(_lock) = lock_socket_dir(&options.socket)
        && socket_identity(&options.socket).is_ok_and(|identity| identity == Some(binding.identity))
    {
        jcode_transport::remove_socket(&options.socket);
    }
    #[cfg(windows)]
    jcode_transport::remove_socket(&options.socket);
    result
}

fn bind(path: &Path) -> Result<Binding> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create companion socket directory {}",
                parent.display()
            )
        })?;
    }
    #[cfg(unix)]
    let _lock = lock_socket_dir(path)?;
    #[cfg(unix)]
    if let Some(previous) = socket_identity(path)? {
        // A slow or still-starting companion may not yet reply to Status.
        // Only a refused connection to the same socket proves it is stale.
        match jcode_transport::SyncStream::connect(path) {
            Ok(_) => anyhow::bail!("jcode companion is already running ({})", path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                if socket_identity(path)? == Some(previous) {
                    std::fs::remove_file(path)?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("failed to check companion socket"),
        }
    }
    #[cfg(windows)]
    if jcode_transport::is_socket_path(path) {
        // A live companion answers. Only a stale socket file may be replaced.
        if jcode_base::companion_client::request_at(
            path,
            &CompanionRequest::Status,
            Duration::from_millis(500),
        )
        .is_ok()
        {
            anyhow::bail!("jcode companion is already running ({})", path.display());
        }
        jcode_transport::remove_socket(path);
    }
    let listener = jcode_transport::Listener::bind(path)
        .with_context(|| format!("failed to bind {}", path.display()))?;
    Ok(Binding {
        listener,
        #[cfg(unix)]
        identity: socket_identity(path)?.context("companion socket disappeared at bind")?,
    })
}

async fn accept_with_retry<T>(mut accept: impl AsyncFnMut() -> std::io::Result<T>) -> T {
    loop {
        match accept().await {
            Ok(connection) => return connection,
            Err(error) => {
                jcode_base::logging::warn(&format!("companion: accept: {error}"));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn serve(stream: jcode_transport::Stream, companion: &Companion) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line).await?;
        if read == 0 {
            return Ok(());
        }
        if line.len() > MAX_REQUEST_BYTES {
            anyhow::bail!("request too large");
        }
        let response = match serde_json::from_str::<CompanionRequest>(line.trim()) {
            Ok(request) => companion.handle(request).await,
            Err(error) => CompanionResponse::error(format!("invalid request: {error}")),
        };
        let mut reply = serde_json::to_string(&response)?;
        reply.push('\n');
        write.write_all(reply.as_bytes()).await?;
    }
}

async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).context("install SIGTERM handler")?;
        tokio::select! {
            received = term.recv() => received.context("SIGTERM signal stream closed")?,
            result = tokio::signal::ctrl_c() => result.context("wait for Ctrl-C")?,
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await.context("wait for Ctrl-C")
    }
}

/// Keep an installed browser bridge current. Previously the browser tool did
/// this inline before an action, adding a GitHub round trip to agent turns.
async fn browser_bridge_updates() {
    let mut tick = tokio::time::interval(BRIDGE_UPDATE_INTERVAL);
    loop {
        tick.tick().await;
        let Some(kind) = jcode_base::browser::saved_browser_preference() else {
            continue;
        };
        match jcode_base::browser::update_bridge_if_newer(kind, false).await {
            Ok(update) => {
                if let Some(note) = update.describe() {
                    jcode_base::logging::info(&format!("companion: {note}"));
                }
            }
            Err(error) => jcode_base::logging::warn(&format!(
                "companion: browser bridge update check failed: {error:#}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn companion() -> Companion {
        companion_with_terminal_launcher(Arc::new(|_, _| Ok(true)))
    }

    fn companion_with_terminal_launcher(terminal_launcher: Arc<TerminalLauncher>) -> Companion {
        Companion {
            lid: Mutex::new(LidState {
                lid: None,
                active_until: None,
            }),
            capabilities: vec!["open".into(), "reveal".into(), "spawn_terminal".into()],
            terminal_launcher,
        }
    }

    #[tokio::test]
    async fn disabled_features_answer_as_unavailable_to_clients() {
        let mut options = CompanionOptions {
            open: false,
            spawn_terminal: false,
            lid: false,
            voice: false,
            ..Default::default()
        };
        assert!(options.capabilities().is_empty());
        let disabled = Companion::new(options.capabilities());
        let response = disabled
            .handle(CompanionRequest::Open {
                target: "https://example.com".into(),
            })
            .await;
        assert!(!response.ok);
        assert!(
            response
                .message
                .ends_with(jcode_base::companion_client::DISABLED_SUFFIX)
        );
        options.open = true;
        options.spawn_terminal = true;
        assert_eq!(
            options.capabilities(),
            vec!["open".to_string(), "reveal".into(), "spawn_terminal".into()]
        );
    }

    #[tokio::test]
    async fn status_reports_protocol_and_capabilities() {
        let response = companion().handle(CompanionRequest::Status).await;
        assert!(response.ok);
        assert_eq!(response.protocol, PROTOCOL_VERSION);
        assert_eq!(response.capabilities[0], "open");
    }

    #[test]
    fn contextual_spawn_request_reconstructs_runtime_and_target_metadata() {
        let request = CompanionRequest::SpawnTerminalWithRuntime {
            program: "/usr/bin/jcode".into(),
            args: vec!["--resume".into(), "ses_context".into()],
            cwd: "/work".into(),
            title: Some("context window".into()),
            kind: Some("swarm-agent".into()),
            session_id: Some("ses_context".into()),
            env: vec![("JCODE_SPAWN_SWARM_ID".into(), "swarm-1".into())],
            client_terminal_env: vec![("TMUX_PANE".into(), "%12".into())],
            runtime_env: vec![
                ("JCODE_SOCKET".into(), "/tmp/connected.sock".into()),
                ("JCODE_API_KEY".into(), "drop".into()),
            ],
            fresh_spawn: true,
        };
        let (command, cwd) = terminal_command_from_request(request).expect("terminal request");
        assert_eq!(command.program, PathBuf::from("/usr/bin/jcode"));
        assert_eq!(command.args, ["--resume", "ses_context"]);
        assert_eq!(command.title.as_deref(), Some("context window"));
        assert_eq!(command.kind.as_deref(), Some("swarm-agent"));
        assert_eq!(command.session_id.as_deref(), Some("ses_context"));
        assert_eq!(
            command.extra_env,
            [("JCODE_SPAWN_SWARM_ID".into(), "swarm-1".into())]
        );
        assert_eq!(
            command.client_terminal_env,
            [("TMUX_PANE".into(), "%12".into())]
        );
        assert_eq!(
            command.runtime_env,
            [("JCODE_SOCKET".into(), "/tmp/connected.sock".into())]
        );
        assert_eq!(cwd, PathBuf::from("/work"));
    }

    #[tokio::test]
    async fn open_rejects_missing_paths_without_launching() {
        let response = companion()
            .handle(CompanionRequest::Open {
                target: "/definitely/not/here/xyz".into(),
            })
            .await;
        assert!(!response.ok);
        assert!(response.message.contains("does not exist"));
    }

    #[test]
    fn power_lease_expires_without_renewal() {
        let companion = companion();
        let start = Instant::now();
        companion.set_power_active(true, start);
        companion.expire_power_lease(start + POWER_LEASE / 2);
        assert!(companion.lid.lock().unwrap().active_until.is_some());
        companion.expire_power_lease(start + POWER_LEASE);
        assert!(companion.lid.lock().unwrap().active_until.is_none());
        companion.set_power_active(true, start);
        companion.set_power_active(false, start);
        assert!(companion.lid.lock().unwrap().active_until.is_none());
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    #[expect(clippy::await_holding_lock, reason = "isolated test home")]
    async fn a_failed_accept_does_not_stop_the_companion() {
        let _lock = jcode_base::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
        let (mut client, server) = jcode_transport::stream_pair().unwrap();
        let mut accepts = [
            Err(std::io::Error::from_raw_os_error(libc::EMFILE)),
            Ok(server),
        ]
        .into_iter();
        let start = tokio::time::Instant::now();
        let stream = accept_with_retry(async || accepts.next().unwrap()).await;
        assert_eq!(accepts.len(), 0);
        assert_eq!(start.elapsed(), Duration::from_secs(1));

        client.write_all(b"{\"op\":\"status\"}\n").await.unwrap();
        client.shutdown().await.unwrap();
        serve(stream, &companion()).await.unwrap();
        let mut reply = String::new();
        BufReader::new(client).read_line(&mut reply).await.unwrap();
        assert!(
            serde_json::from_str::<CompanionResponse>(&reply)
                .unwrap()
                .ok
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn serves_requests_over_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("companion.sock");
        let listener = bind(&path).unwrap().listener;
        let companion = Arc::new(companion());
        let server = {
            let companion = companion.clone();
            tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                serve(stream, &companion).await.unwrap();
            })
        };
        let client_path = path.clone();
        let response = tokio::task::spawn_blocking(move || {
            jcode_base::companion_client::request_at(
                &client_path,
                &CompanionRequest::Status,
                Duration::from_secs(2),
            )
        })
        .await
        .unwrap()
        .unwrap();
        assert!(response.ok);
        assert!(response.message.starts_with("jcode companion"));
        server.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn contextual_spawn_crosses_socket_and_launches_with_filtered_runtime() {
        async fn request(path: PathBuf, request: CompanionRequest) -> CompanionResponse {
            tokio::task::spawn_blocking(move || {
                jcode_base::companion_client::request_at(&path, &request, Duration::from_secs(2))
            })
            .await
            .unwrap()
            .unwrap()
        }

        let dir = tempfile::Builder::new()
            .prefix("jcode-companion-socket-test-")
            .tempdir_in("/tmp")
            .unwrap();
        let path = dir.path().join("contextual-companion.sock");
        let listener = bind(&path).unwrap().listener;
        let captured = Arc::new(Mutex::new(Vec::new()));
        let launcher_capture = captured.clone();
        let companion = Arc::new(companion_with_terminal_launcher(Arc::new(
            move |command, cwd| {
                launcher_capture.lock().unwrap().push((command, cwd));
                Ok(true)
            },
        )));
        let server = {
            let companion = companion.clone();
            tokio::spawn(async move {
                for _ in 0..2 {
                    let (stream, _) = listener.accept().await.unwrap();
                    serve(stream, &companion).await.unwrap();
                }
            })
        };

        let contextual = request(
            path.clone(),
            CompanionRequest::SpawnTerminalWithRuntime {
                program: "/usr/bin/jcode".into(),
                args: vec![
                    "--resume".into(),
                    "ses_context".into(),
                    "--label".into(),
                    "work tree".into(),
                ],
                cwd: "/work/tree".into(),
                title: Some("context window".into()),
                kind: Some("swarm-agent".into()),
                session_id: Some("ses_context".into()),
                env: vec![("JCODE_SPAWN_SWARM_ID".into(), "swarm-1".into())],
                client_terminal_env: vec![("TMUX_PANE".into(), "%12".into())],
                runtime_env: vec![
                    ("JCODE_SOCKET".into(), "/tmp/new-pane.sock".into()),
                    ("JCODE_RUNTIME_DIR".into(), "/tmp/new-pane-runtime".into()),
                    ("JCODE_API_KEY".into(), "must-not-cross".into()),
                ],
                fresh_spawn: true,
            },
        )
        .await;
        assert!(contextual.ok, "{}", contextual.message);

        let legacy = request(
            path.clone(),
            CompanionRequest::SpawnTerminal {
                program: "/usr/bin/jcode".into(),
                args: vec!["--version".into()],
                cwd: "/work/no-context".into(),
                title: Some("plain window".into()),
                kind: Some("manual".into()),
                session_id: None,
                env: vec![("JCODE_SPAWN_SWARM_ID".into(), "swarm-2".into())],
                client_terminal_env: vec![("TMUX_PANE".into(), "%13".into())],
            },
        )
        .await;
        assert!(legacy.ok, "{}", legacy.message);
        server.await.unwrap();

        let captured = captured.lock().unwrap();
        assert_eq!(captured.len(), 2);
        let (contextual, cwd) = &captured[0];
        assert_eq!(contextual.program, PathBuf::from("/usr/bin/jcode"));
        assert_eq!(
            contextual.args,
            ["--resume", "ses_context", "--label", "work tree"]
        );
        assert_eq!(cwd, &PathBuf::from("/work/tree"));
        assert_eq!(contextual.title.as_deref(), Some("context window"));
        assert_eq!(contextual.kind.as_deref(), Some("swarm-agent"));
        assert_eq!(contextual.session_id.as_deref(), Some("ses_context"));
        assert_eq!(
            contextual.extra_env,
            [("JCODE_SPAWN_SWARM_ID".into(), "swarm-1".into())]
        );
        assert_eq!(
            contextual.client_terminal_env,
            [("TMUX_PANE".into(), "%12".into())]
        );
        assert!(contextual.fresh_spawn);
        assert_eq!(
            contextual.runtime_env,
            [
                ("JCODE_SOCKET".into(), "/tmp/new-pane.sock".into()),
                ("JCODE_RUNTIME_DIR".into(), "/tmp/new-pane-runtime".into()),
            ]
        );
        assert!(
            !contextual
                .runtime_env
                .iter()
                .any(|(key, _)| key == "JCODE_API_KEY")
        );

        let (legacy, cwd) = &captured[1];
        assert_eq!(legacy.program, PathBuf::from("/usr/bin/jcode"));
        assert_eq!(legacy.args, ["--version"]);
        assert_eq!(cwd, &PathBuf::from("/work/no-context"));
        assert_eq!(legacy.title.as_deref(), Some("plain window"));
        assert_eq!(legacy.kind.as_deref(), Some("manual"));
        assert_eq!(legacy.session_id, None);
        assert_eq!(
            legacy.extra_env,
            [("JCODE_SPAWN_SWARM_ID".into(), "swarm-2".into())]
        );
        assert_eq!(
            legacy.client_terminal_env,
            [("TMUX_PANE".into(), "%13".into())]
        );
        assert!(!legacy.fresh_spawn);
        assert!(legacy.runtime_env.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bind_never_unlinks_an_unrelated_file_or_a_contended_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("companion.sock");
        std::fs::write(&path, "not a socket").unwrap();
        assert!(bind(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not a socket");
        std::fs::remove_file(&path).unwrap();

        let original = bind(&path).unwrap().identity;
        let _other_start = lock_socket_dir(&path).unwrap();
        assert!(bind(&path).is_err());
        assert_eq!(socket_identity(&path).unwrap(), Some(original));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn refuses_to_replace_a_live_companion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("companion.sock");
        let listener = bind(&path).unwrap().listener;
        let companion = Arc::new(companion());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            serve(stream, &companion).await.unwrap();
        });
        let probe = path.clone();
        let error = tokio::task::spawn_blocking(move || bind(&probe).err())
            .await
            .unwrap()
            .expect("second bind must fail");
        assert!(error.to_string().contains("already running"));
        server.await.unwrap();
        // A stale socket file (no listener) is replaced.
        drop(bind(&path).unwrap());
    }
}
