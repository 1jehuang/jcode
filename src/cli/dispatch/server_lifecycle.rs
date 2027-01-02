use super::*;
use crate::serverless_client::daemon_pool;

/// The hosted gateway does not run the local server's heap watchdog. In
/// particular, a draining gateway can retain a large transcript burst for
/// hours without another turn ending. Keep its listener and workers intact.
pub(super) async fn wait_for_gateway_shutdown() -> std::io::Result<()> {
    let shutdown = tokio::signal::ctrl_c();
    let threshold = crate::process_memory::retention_trim_threshold_bytes();
    if !cfg!(target_os = "linux") || threshold == u64::MAX {
        return shutdown.await;
    }

    const PERIOD: std::time::Duration = std::time::Duration::from_secs(60);
    let maintenance = async move {
        loop {
            // Delay the first check and never queue catch-up checks. The
            // allocator can take arena locks, so stay off the I/O pool.
            tokio::time::sleep(PERIOD).await;
            if let Err(error) = tokio::task::spawn_blocking(move || {
                crate::process_memory::release_retained_heap_if_excessive(
                    "gateway_retention_watchdog",
                    threshold,
                    PERIOD,
                );
            })
            .await
            {
                break error;
            }
        }
    };
    tokio::pin!(shutdown);
    tokio::select! {
        result = &mut shutdown => result,
        error = maintenance => {
            crate::logging::warn(&format!("Gateway heap maintenance stopped: {error}"));
            shutdown.await
        }
    }
}

/// Check local-only options before any service or login access.
#[cfg(target_os = "linux")]
pub(super) async fn run_laptop(
    args: &Args,
    action: &crate::cli::args::LaptopCommand,
) -> Result<()> {
    use crate::cli::args::LaptopCommand;
    use crate::tool::remote_exec::laptop;

    anyhow::ensure!(
        args.ssh.is_none()
            && args.socket.is_none()
            && args.cwd.is_none()
            && args.remote_working_dir.is_none()
            && !args.serverless
            && args.serverless_host.is_none()
            && args.serverless_url.is_none(),
        "`jcode server laptop` is local only. Use `enable --workdir` for the starting directory."
    );
    crate::env::set_var("JCODE_NON_INTERACTIVE", "1");
    match action {
        LaptopCommand::Enable { name, workdir } => laptop::enable(name.clone(), workdir.clone()),
        LaptopCommand::Disable => laptop::disable(),
        LaptopCommand::Status => laptop::status(),
        LaptopCommand::Run => Box::pin(laptop::run()).await,
    }
}

/// A serverless API endpoint must never poll the local daemon spawner.
#[cfg(unix)]
pub(super) async fn prepare_api_daemon(
    serverless: bool,
    ready: impl std::future::Future<Output = bool>,
    spawn_local: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    if serverless {
        if !ready.await {
            anyhow::bail!(
                "api: serverless daemon is unavailable, refusing to start a local daemon"
            );
        }
        return Ok(());
    }
    tokio::time::timeout(std::time::Duration::from_secs(30), spawn_local)
        .await
        .context("api --stdio: timed out starting the jcode server")?
}

pub(super) async fn await_serverless_startup(
    startup: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(30), startup)
        .await
        .context("serverless: timed out preparing the gateway runtime")?
}

/// A terminal needs the gateway HTTP client just for bootstrap. Loading the
/// system roots allocates thousands of temporary objects. On glibc the
/// worker's thread cache and faulted stack pages would otherwise outlive
/// them for the life of the terminal. A blocking-pool thread is reused too.
/// Drive this one future on a disposable thread, using the existing reactor.
pub(super) async fn terminal_startup(
    pooled: bool,
    startup: impl std::future::Future<Output = Result<()>> + Send + 'static,
) -> Result<()> {
    if !pooled
        || !cfg!(all(
            target_os = "linux",
            target_env = "gnu",
            not(feature = "jemalloc")
        ))
    {
        return await_serverless_startup(startup).await;
    }

    let runtime = tokio::runtime::Handle::current();
    let (mut done, result) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("jcode-bootstrap".into())
        .spawn(move || {
            runtime.block_on(async move {
                tokio::select! {
                    biased;
                    // Don't continue an exchange or launch a daemon after the
                    // task that owns startup has gone away.
                    _ = done.closed() => {}
                    outcome = await_serverless_startup(startup) => {
                        if done.send(outcome).is_err() {
                            // Cancellation can race the selected startup result.
                            crate::logging::debug("Serverless bootstrap owner already exited");
                        }
                    }
                }
            });
        })
        .context("could not start serverless bootstrap thread")?;
    result
        .await
        .context("serverless bootstrap thread exited without a result")?
}

pub(crate) async fn server_is_running() -> bool {
    server_is_running_at(&server::socket_path()).await
}

pub(super) async fn wait_for_existing_reload_server(context: &str) -> bool {
    if let Some(state) = server::recent_reload_state(std::time::Duration::from_secs(30)) {
        match state.phase {
            server::ReloadPhase::Starting => {
                crate::logging::info(&format!(
                    "Reload state=starting during {}; waiting for existing server to return",
                    context
                ));
                return wait_for_reloading_server().await;
            }
            server::ReloadPhase::Failed => {
                crate::logging::warn(&format!(
                    "Reload state=failed during {} on {}: {}; recent_state={}",
                    context,
                    server::socket_path().display(),
                    state
                        .detail
                        .unwrap_or_else(|| "unknown reload failure".to_string()),
                    server::reload_state_summary(std::time::Duration::from_secs(60))
                ));
            }
            server::ReloadPhase::SocketReady => {}
        }
    }

    false
}

pub(crate) async fn wait_for_resuming_server(context: &str, timeout: std::time::Duration) -> bool {
    let socket_path = server::socket_path();
    let start = std::time::Instant::now();
    let mut announced = false;

    while start.elapsed() < timeout {
        if server_is_running_at(&socket_path).await {
            crate::logging::info(&format!(
                "Server became available during resume wait for {} after {}ms",
                context,
                start.elapsed().as_millis()
            ));
            return true;
        }

        if !announced {
            crate::logging::info(&format!(
                "Server not ready during {}; waiting up to {}ms for a resumed/reloading server before spawning a replacement",
                context,
                timeout.as_millis()
            ));
            announced = true;
        }

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    false
}

pub(crate) async fn wait_for_reloading_server() -> bool {
    match server::await_reload_handoff(&server::socket_path(), std::time::Duration::from_secs(30))
        .await
    {
        server::ReloadWaitStatus::Ready => true,
        server::ReloadWaitStatus::Failed(detail) => {
            crate::logging::warn(&format!(
                "Reload handoff failed while waiting for server on {}: {}; recent_state={}",
                server::socket_path().display(),
                detail.unwrap_or_else(|| "unknown reload failure".to_string()),
                server::reload_state_summary(std::time::Duration::from_secs(60))
            ));
            false
        }
        server::ReloadWaitStatus::Idle => false,
        server::ReloadWaitStatus::Waiting { .. } => false,
    }
}

pub(super) async fn server_is_running_at(path: &std::path::Path) -> bool {
    // Check liveness before performing a protocol handshake. On Windows the
    // named pipe may be busy while another client is connecting; that already
    // proves a daemon exists, while a handshake connect can otherwise wait in
    // the transport's ERROR_PIPE_BUSY retry loop and block server startup.
    server::has_live_listener(path).await || server::is_server_ready(path).await
}

pub(super) fn spawn_lock_path(socket_path: &std::path::Path) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{}.spawning", socket_path.display()))
}

pub(super) struct SpawnLockGuard {
    _file: std::fs::File,
    path: std::path::PathBuf,
}

impl Drop for SpawnLockGuard {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::logging::warn(&format!(
                "Cannot remove spawn lock {}: {error}",
                self.path.display()
            ));
        }
    }
}

pub(super) fn try_acquire_spawn_lock(path: &std::path::Path) -> Result<Option<SpawnLockGuard>> {
    use std::fs::OpenOptions;

    // The client acquires this lock before the daemon creates its socket directory.
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        crate::storage::ensure_runtime_or_custom_dir(parent).with_context(|| {
            format!(
                "Failed to prepare JCode runtime directory {}",
                parent.display()
            )
        })?;
    }
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(SpawnLockGuard {
            _file: file,
            path: path.to_path_buf(),
        })),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

pub(super) async fn acquire_spawn_lock_or_wait(
    socket_path: &std::path::Path,
    announce: bool,
) -> Result<Option<SpawnLockGuard>> {
    let lock_path = spawn_lock_path(socket_path);
    let wait_start = std::time::Instant::now();
    let wait_timeout = std::time::Duration::from_secs(10);
    let mut announced_wait = false;

    loop {
        if let Some(lock) = try_acquire_spawn_lock(&lock_path)? {
            return Ok(Some(lock));
        }

        if server_is_running_at(socket_path).await {
            return Ok(None);
        }

        if announce && !announced_wait {
            output::stderr_info("Another client is starting the server, waiting...");
            announced_wait = true;
        }

        if wait_start.elapsed() >= wait_timeout {
            anyhow::bail!(
                "Timed out waiting for another client to start server at {}",
                socket_path.display()
            );
        }

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

pub(crate) async fn maybe_prompt_server_bootstrap_login(
    provider_choice: &ProviderChoice,
) -> Result<()> {
    startup_profile::mark("cred_check_start");

    // Normal interactive launches perform onboarding inside the TUI, and an
    // explicit provider choice never needs auto-detection here. Avoid probing
    // every credential backend unless the caller explicitly opted into the
    // legacy headless CLI bootstrap flow. On Windows those reads may trigger
    // expensive security-product inspection even when credentials are already
    // configured, delaying every cold launch before the server is spawned.
    let cli_bootstrap_requested = jcode_env::var_os("JCODE_CLI_BOOTSTRAP_LOGIN").is_some();
    if !should_detect_cli_bootstrap_credentials(provider_choice, cli_bootstrap_requested) {
        startup_profile::mark("cred_check_done");
        return Ok(());
    }

    let cred_state = detect_bootstrap_credentials().await;
    startup_profile::mark("cred_check_done");

    // Onboarding now happens entirely inside the TUI. We deliberately do *not*
    // run the blocking CLI "Approve sources" import prompt or the
    // "Choose a provider" selection menu here: a brand-new user launches
    // straight into the TUI, which detects the missing credentials and walks
    // them through login / external-auth import / model selection in the guided
    // first-run flow. The server is happy to spawn unauthenticated and the TUI
    // drives `/login` from there.
    //
    // The only thing left to honor at the CLI layer is an explicit headless
    // bootstrap (e.g. CI / non-interactive provisioning), which opts in via the
    // `JCODE_CLI_BOOTSTRAP_LOGIN` env var.
    if cred_state.has_any {
        return Ok(());
    }

    if auth::AuthStatus::has_any_untrusted_external_auth() {
        provider_init::maybe_run_external_auth_auto_import_flow().await?;
        if detect_bootstrap_credentials().await.has_any {
            return Ok(());
        }
    }

    let provider = provider_init::prompt_login_provider_selection(
        &provider_catalog::server_bootstrap_login_providers(),
        "No credentials found. Let's log in!\n\nChoose a provider:",
    )?;
    login::run_login_provider(provider, None, login::LoginOptions::default()).await?;
    provider_init::apply_login_provider_profile_env(provider);
    output::stderr_blank_line();

    Ok(())
}

pub(super) fn should_detect_cli_bootstrap_credentials(
    provider_choice: &ProviderChoice,
    cli_bootstrap_requested: bool,
) -> bool {
    cli_bootstrap_requested && *provider_choice == ProviderChoice::Auto
}

pub(super) struct BootstrapCredentialState {
    pub(super) has_any: bool,
}

pub(super) async fn detect_bootstrap_credentials() -> BootstrapCredentialState {
    let (has_claude, has_openai) = tokio::join!(
        tokio::task::spawn_blocking(|| auth::claude::load_credentials().is_ok()),
        tokio::task::spawn_blocking(|| auth::codex::load_credentials().is_ok()),
    );
    let has_claude = has_claude.unwrap_or(false);
    let has_openai = has_openai.unwrap_or(false);
    let has_openrouter = provider::openrouter::has_credentials();
    let has_copilot = auth::copilot::has_copilot_credentials();
    let has_api_key = jcode_env::var("ANTHROPIC_API_KEY").is_ok();

    BootstrapCredentialState {
        has_any: has_claude || has_openai || has_openrouter || has_copilot || has_api_key,
    }
}

pub(crate) async fn spawn_server(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
) -> Result<()> {
    spawn_server_with_executable(provider_choice, model, provider_profile, None).await
}

/// Lifecycle of a spawned `jcode serve` child.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ServerLifetime {
    /// The long-lived shared daemon: survives this process and serves later
    /// clients.
    #[default]
    Shared,
    /// Account-scoped relay. Retains its grant, never its first client's PID.
    ServerlessPool,
    /// The originating process may differ from the client doing a reconnect.
    OwnedBy(u32),
}

impl ServerLifetime {
    pub(super) fn on_socket(self, socket: &std::path::Path) -> Self {
        if daemon_pool::is_pool_path(socket) {
            return Self::ServerlessPool;
        }
        server::per_run_server_owner(socket)
            .map(Self::OwnedBy)
            .unwrap_or(self)
    }
}

pub(super) async fn spawn_server_with_executable(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
    executable: Option<std::path::PathBuf>,
) -> Result<()> {
    spawn_server_with_lifetime(
        provider_choice,
        model,
        provider_profile,
        executable,
        ServerLifetime::Shared,
        true,
    )
    .await
}

/// Start an ephemeral server owned by this process on the socket it dials.
///
/// Headless `jcode run` runs its agent in-process, so `--socket X` selects a
/// path that nothing ever binds and the `swarm` tool has no server to talk to
/// (issue #1748). This gives that run a server for as long as it lives: the
/// child is marked `--temporary-server --owner-pid <our pid>`, so it shuts
/// itself down within seconds of the run exiting.
///
/// The current executable is used deliberately instead of the shared-server
/// update candidate: a run started from a locally built binary must be served
/// by that same binary, or `--socket`-isolated self-dev checks would silently
/// measure the installed build (see AGENTS.md, "Verifying a change at
/// runtime").
pub(crate) async fn spawn_owned_server(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
) -> Result<()> {
    spawn_owned_server_with_announce(provider_choice, model, provider_profile, true).await
}

/// Like [`spawn_owned_server`], but lets callers that run after the TUI has
/// taken over the terminal (the background serverless boot) keep the startup
/// notice out of stderr, where it would be painted over the alternate screen.
pub(crate) async fn spawn_owned_server_with_announce(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
    announce: bool,
) -> Result<()> {
    spawn_server_with_lifetime(
        provider_choice,
        model,
        provider_profile,
        None,
        ServerLifetime::OwnedBy(std::process::id()),
        announce,
    )
    .await
}

/// Let a headless one-shot `jcode run` start a server on demand.
///
/// `jcode run` hosts its agent in-process, so there is no server for tools
/// that need one. Registering the spawner here (rather than at startup) keeps
/// it to the `run` command: interactive and client launches already bootstrap
/// a daemon through their own paths. Nothing is started by registering. The
/// first tool that cannot reach a server triggers the spawn, so runs that never
/// use `swarm` keep their current startup cost.
///
/// Which server gets started follows the dialed socket:
///
/// - Shared socket (no `--socket`): the long-lived daemon, exactly as
///   `jcode server start` or a TUI launch would start it. An ephemeral server
///   here would squat the path every later client uses and then vanish with
///   this run.
/// - Custom `--socket`: a server owned by this run. The caller asked for an
///   isolated socket, so nobody else is waiting on it, and the run must not
///   leave a daemon behind on a one-off path.
pub(super) fn register_on_demand_server_spawner_for_run(
    provider_choice: ProviderChoice,
    model: Option<String>,
    provider_profile: Option<String>,
) {
    crate::server_spawn::register_on_demand_server_spawner(Box::new(move || {
        let model = model.clone();
        let provider_profile = provider_profile.clone();
        Box::pin(async move {
            let model = model.as_deref();
            let provider_profile = provider_profile.as_deref();
            if server::socket_path_is_custom() {
                spawn_owned_server(&provider_choice, model, provider_profile).await
            } else {
                spawn_server(&provider_choice, model, provider_profile).await
            }
        })
    }));
}

/// The `serve` subcommand argv for a spawned server of the given lifetime.
///
/// Split out so the contract with `Command::Serve` is testable without
/// starting a process.
pub(super) fn serve_subcommand_args(lifetime: ServerLifetime) -> Vec<String> {
    let mut args = vec!["serve".to_string()];
    if lifetime != ServerLifetime::Shared {
        args.push("--temporary-server".to_string());
    }
    if let ServerLifetime::OwnedBy(owner_pid) = lifetime {
        args.push("--owner-pid".to_string());
        args.push(owner_pid.to_string());
    }
    args
}

pub(super) async fn spawn_server_with_lifetime(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
    executable: Option<std::path::PathBuf>,
    lifetime: ServerLifetime,
    announce: bool,
) -> Result<()> {
    let socket_path = server::socket_path();
    if server_is_running_at(&socket_path).await {
        startup_profile::mark("server_ready");
        return Ok(());
    }

    // Both TUI recovery paths call the default spawner, and another attached
    // client can get here first. The socket's explicit owner wins over either
    // caller's default, including on-demand tools from a secondary `run`.
    let lifetime = lifetime.on_socket(&socket_path);

    // The reload marker describes the shared daemon's handoff. An owned server
    // has no predecessor to wait for, and waiting on a marker written by the
    // shared daemon would stall this run for the handoff timeout.
    let awaits_reload_handoff = lifetime == ServerLifetime::Shared;

    if awaits_reload_handoff && wait_for_existing_reload_server("server spawn").await {
        startup_profile::mark("server_ready");
        return Ok(());
    }

    let _spawn_lock = if cfg!(unix) || lifetime == ServerLifetime::ServerlessPool {
        let Some(lock) = acquire_spawn_lock_or_wait(&socket_path, announce).await? else {
            startup_profile::mark("server_ready");
            return Ok(());
        };
        Some(lock)
    } else {
        None
    };

    if server_is_running_at(&socket_path).await {
        startup_profile::mark("server_ready");
        return Ok(());
    }

    if awaits_reload_handoff && wait_for_existing_reload_server("server spawn after lock").await {
        startup_profile::mark("server_ready");
        return Ok(());
    }

    startup_profile::mark("server_spawn_start");
    let notice = match lifetime {
        ServerLifetime::Shared => "Starting server...".to_string(),
        ServerLifetime::ServerlessPool => "Starting shared serverless daemon...".to_string(),
        ServerLifetime::OwnedBy(_) => format!(
            "Starting a temporary server on {} for this run...",
            socket_path.display()
        ),
    };
    if announce {
        output::stderr_info(notice);
    } else {
        crate::logging::info(&notice);
    }
    let client_requested_selfdev = selfdev::client_selfdev_requested();
    let exe = match lifetime {
        ServerLifetime::OwnedBy(_) | ServerLifetime::ServerlessPool => std::env::current_exe(),
        ServerLifetime::Shared => executable
            .or_else(|| {
                build::shared_server_update_candidate(client_requested_selfdev)
                    .map(|(path, _)| path)
            })
            .map(Ok)
            .unwrap_or_else(std::env::current_exe),
    }
    .context("Could not determine executable path for server spawn")?;
    // Use the overlay, including the grant installed by background startup.
    let mut cmd = jcode_env::command(&exe);
    cmd.env_remove(selfdev::CLIENT_SELFDEV_ENV);
    // Only the ordinary local daemon must be stripped of hosted state.
    if lifetime == ServerLifetime::Shared {
        for key in crate::serverless_client::SERVERLESS_SESSION_ENV {
            cmd.env_remove(key);
        }
    }
    if client_requested_selfdev {
        cmd.env("JCODE_DEBUG_CONTROL", "1");
    }
    if lifetime == ServerLifetime::ServerlessPool {
        cmd.env_remove("JCODE_SERVER_OWNER_PID")
            .env_remove("JCODE_PER_RUN_SERVER_OWNER_PID")
            .arg("--provider")
            .arg(daemon_pool::launch_provider(&socket_path)?);
    } else {
        cmd.arg("--provider").arg(provider_choice.as_arg_value());
    }
    // The interactive TUI owns first-run onboarding/login. Let the spawned
    // server boot with a deferred (credential-less) provider when nothing is
    // configured yet, instead of bailing; the TUI activates a provider via the
    // in-TUI `/login` flow. See init_provider_with_options.
    cmd.env("JCODE_DEFERRED_AUTH_BOOTSTRAP", "1");
    if let Some(provider_profile) = provider_profile {
        cmd.arg("--provider-profile").arg(provider_profile);
    }
    if let Some(model) = model
        && lifetime != ServerLifetime::ServerlessPool
    {
        cmd.arg("--model").arg(model);
    }
    cmd.args(serve_subcommand_args(lifetime));
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());

    #[cfg(unix)]
    {
        let _child = server::spawn_server_notify(&mut cmd).await?;
        startup_profile::mark("server_ready");
    }
    #[cfg(not(unix))]
    {
        use std::io::Read;

        let mut child = cmd.spawn()?;
        let start = std::time::Instant::now();
        // Windows server bootstrap can legitimately take tens of seconds on
        // slow hosts (auth preflights + provider init were observed at 15-60s
        // on a Windows Server VPS, issue #503). The child's liveness is
        // checked every poll, so a generous budget only delays the error for
        // a genuinely hung server, while a crashed server still fails fast
        // with its stderr.
        let timeout = std::time::Duration::from_secs(120);
        while start.elapsed() < timeout {
            if server::has_live_listener(&socket_path).await {
                startup_profile::mark("server_ready");
                return Ok(());
            }

            if let Some(status) = child.try_wait()? {
                let mut stderr = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    if let Err(error) = pipe.read_to_string(&mut stderr) {
                        crate::logging::warn(&format!("Cannot read failed server stderr: {error}"));
                    }
                }
                let detail = stderr.trim();
                if detail.is_empty() {
                    anyhow::bail!("Server exited before becoming ready (status: {})", status);
                }
                anyhow::bail!(
                    "Server exited before becoming ready (status: {}). {}",
                    status,
                    detail
                );
            }

            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        anyhow::bail!(
            "Timed out waiting for server to become ready at {} after {}ms",
            server::socket_path().display(),
            timeout.as_millis()
        );
    }

    #[cfg(unix)]
    Ok(())
}

/// True when the shared server accepts a fresh connection and answers a ping.
///
/// A Ping is a one-shot control request, so sending it over the held keepalive
/// connection would make the server close that connection after replying.
/// Probe through a short-lived client instead.
pub(super) async fn keepalive_server_answers_ping() -> bool {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut probe = server::Client::connect().await?;
        probe.ping().await
    })
    .await
    .is_ok_and(|result| result.unwrap_or(false))
}

pub(super) async fn run_server_keepalive(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
) -> Result<()> {
    let mut owner_closed = tokio::task::spawn_blocking(|| {
        let mut stdin = std::io::stdin();
        let mut buffer = [0u8; 256];
        loop {
            match std::io::Read::read(&mut stdin, &mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    });
    let mut client: Option<server::Client> = None;
    let mut first_attempt = true;
    let mut unhealthy_server_hold_skip = false;

    loop {
        let delay = if first_attempt {
            first_attempt = false;
            std::time::Duration::ZERO
        } else if client.is_some() {
            std::time::Duration::from_secs(30)
        } else {
            std::time::Duration::from_secs(1)
        };
        tokio::select! {
            _ = &mut owner_closed => return Ok(()),
            _ = tokio::time::sleep(delay) => {
                if client.is_some() {
                    if keepalive_server_answers_ping().await {
                        continue;
                    }
                    // Release the hold before anything else. A server that has
                    // a listener but no longer answers must not be pinned: the
                    // held connection is what kept such zombies alive for days
                    // (issue #1887). Without it the server's idle exit can run.
                    client = None;
                    unhealthy_server_hold_skip = true;
                }
                if !server::has_live_listener(&server::socket_path()).await {
                    unhealthy_server_hold_skip = false;
                    if spawn_server(provider_choice, model, provider_profile).await.is_err() {
                        continue;
                    }
                } else if unhealthy_server_hold_skip {
                    // Give the unresponsive server one full interval with no
                    // hold so it can idle-exit before we probe it again.
                    unhealthy_server_hold_skip = false;
                    continue;
                }
                if keepalive_server_answers_ping().await
                    && let Ok(connected) = server::Client::connect().await
                {
                    client = Some(connected);
                }
            }
        }
    }
}
