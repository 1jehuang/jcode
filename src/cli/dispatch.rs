#![cfg_attr(test, allow(clippy::await_holding_lock))]

use anyhow::{Context, Result};
use std::io::IsTerminal;
use std::process::Stdio;
use std::time::Instant;

use super::args::{
    AmbientCommand, Args, AuthCommand, CloudCommand, CloudSessionsCommand, Command, MemoryCommand,
    ModelCommand, ProviderCommand, RestartCommand, ServerCommand, SessionCommand,
    TranscriptModeArg,
};
use crate::{
    agent, auth, build, provider, provider_catalog, server, session, setup_hints, startup_profile,
    tui,
};

use super::tui_launch::boxed_command;
use super::{
    account, acp, commands, debug, hot_exec, login, output, provider_init, selfdev, terminal,
    tui_launch,
};
use crate::serverless_client::daemon_pool;
use provider_init::ProviderChoice;

#[path = "dispatch_debug_parent.rs"]
mod debug_parent;
use debug_parent::*;
/// Optional configuration may be absent, but invalid Unicode is diagnostic.
fn optional_env(key: &str) -> Option<String> {
    match jcode_env::var(key) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => {
            crate::logging::warn(&format!("Cannot read {key}: {error}"));
            None
        }
    }
}

#[cfg(unix)]
fn validate_serverless_context_guard(required: bool, serverless: bool) -> Result<()> {
    anyhow::ensure!(
        !required || serverless,
        "--require-serverless-context requires --serverless and cannot use local inference"
    );
    Ok(())
}

pub(crate) async fn run_main(mut args: Args) -> Result<()> {
    #[cfg(target_os = "linux")]
    if let Some(Command::Server {
        action: ServerCommand::Laptop { action },
    }) = args.command
    {
        use super::args::LaptopCommand;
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
        return match action {
            LaptopCommand::Enable { name, workdir } => laptop::enable(name, workdir),
            LaptopCommand::Disable => laptop::disable(),
            LaptopCommand::Status => laptop::status(),
            LaptopCommand::Run => Box::pin(laptop::run()).await,
        };
    }
    #[cfg(unix)]
    if let Some(Command::ApiBridge {
        require_serverless_context,
        ..
    }) = &args.command
    {
        validate_serverless_context_guard(
            *require_serverless_context,
            args.serverless && !args.no_serverless,
        )?;
    }
    arm_debug_client_parent_death_signal();
    // Sharing has its own direct, read-only login exchange. Never bootstrap a
    // provider, upload a vault, start a daemon or route it through SSH.
    if let Some(Command::Server {
        action:
            ServerCommand::Share {
                name,
                workdir,
                session,
                all_chats,
            },
    }) = args.command
    {
        anyhow::ensure!(
            args.ssh.is_none()
                && args.socket.is_none()
                && args.remote_working_dir.is_none()
                && args.serverless_host.is_none()
                && args
                    .serverless_url
                    .as_deref()
                    .is_none_or(|url| url == crate::serverless_client::DEFAULT_SERVERLESS_URL),
            "`jcode server share` connects this computer directly to https://runtime.jcode.sh only"
        );
        crate::env::set_var("JCODE_NON_INTERACTIVE", "1");
        return Box::pin(crate::tool::remote_exec::share_mobile_device(
            name, workdir, session, all_chats,
        ))
        .await;
    }
    if args.ssh.is_some() {
        // A remote session ID and working directory belong to the remote host.
        // Do not run local resume lookup, provider bootstrap, or self-dev setup.
        return boxed_command(|| super::ssh::run(args)).await;
    }
    // Import is a narrow stdin-only credential operation. Do not trigger config
    // migrations, provider discovery, or unrelated credential imports first.
    if let Some(Command::Auth(AuthCommand::Import { json, .. })) = &args.command {
        return super::auth_import::run(&args.provider, *json);
    }
    // Explicit MCP management is independent of provider profiles, sessions,
    // and the daemon. In particular, list must remain offline and scriptable.
    if matches!(args.command, Some(Command::Mcp { .. })) {
        let Some(Command::Mcp { action }) = args.command else {
            unreachable!("MCP command checked above");
        };
        return super::mcp::run(action).await;
    }
    // The standalone picker is the entire command, not a resume ID lookup.
    // In particular, cancelling it must not continue into provider/agent startup
    // with an empty session ID.
    if args.resume.as_deref() == Some("") {
        return tui_launch::list_sessions();
    }
    resolve_resume_arg(&mut args)?;

    // One-time config migration: users whose config.toml still carries the old
    // baked-in `swarm_spawn_mode = "visible"` default get flipped to the
    // current `inline` default. Cheap (single file read, marker-gated), and it
    // must run before the config cache is first populated.
    crate::config::Config::migrate_legacy_swarm_spawn_mode_once();
    // One-time config migration: force idle_animation off for all existing
    // users; anyone re-enabling it afterwards keeps their choice.
    crate::config::Config::migrate_idle_animation_off_once();

    if let Some(profile_name) = args
        .provider_profile
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        provider_catalog::apply_named_provider_profile_env(profile_name)?;
        crate::env::set_var("JCODE_PROVIDER_PROFILE_NAME", profile_name);
        crate::env::set_var("JCODE_PROVIDER_PROFILE_ACTIVE", "1");
        args.provider = provider_choice_for_named_profile(profile_name);
    }

    if let Some(tool_profile) = args.tool_profile.as_deref() {
        crate::env::set_var("JCODE_TOOL_PROFILE", tool_profile);
    }
    if let Some(tools) = args.tools.as_deref() {
        crate::env::set_var("JCODE_TOOLS", tools);
    }
    if let Some(disabled_tools) = args.disabled_tools.as_deref() {
        crate::env::set_var("JCODE_DISABLED_TOOLS", disabled_tools);
    }
    if args.disable_base_tools {
        crate::env::set_var("JCODE_DISABLE_BASE_TOOLS", "1");
    }
    if let Some(mcp_tools) = args.mcp_tools.as_deref() {
        crate::env::set_var("JCODE_MCP_TOOLS", mcp_tools);
    }
    if let Some(threshold) = args.mcp_tools_token_threshold {
        crate::env::set_var("JCODE_MCP_TOOLS_TOKEN_THRESHOLD", threshold.to_string());
    }
    if args.tool_profile.is_some()
        || args.tools.is_some()
        || args.disabled_tools.is_some()
        || args.disable_base_tools
        || args.mcp_tools.is_some()
        || args.mcp_tools_token_threshold.is_some()
    {
        crate::config::invalidate_config_cache();
    }

    // Serverless is opt-in until its onboarding flow is ready for everyone.
    // Opt in with --serverless or JCODE_SERVERLESS=1.
    if should_default_to_serverless(
        args.serverless,
        args.no_serverless,
        args.command.is_some(),
        args.socket.is_some(),
        serverless_default_enabled,
    ) {
        args.serverless = true;
    }
    // Opting out has to clear inherited serverless state, not just skip the
    // opt-in above. `JCODE_SERVERLESS_*` is process-global and inherited, so a
    // client launched from a serverless session (or by the companion) still
    // carries a grant and `JCODE_SERVERLESS_RUNTIME`, and every session it
    // creates is labelled serverless however the flag was spelled.
    if args.no_serverless {
        if args.socket.is_none() && daemon_pool::is_pool_path(&server::socket_path()) {
            crate::env::remove_var("JCODE_SOCKET");
        }
        crate::serverless_client::clear_serverless_env();
    }
    if let Some(owner) = hot_exec::take_local_resume(
        args.resume.as_deref(),
        args.no_serverless
            && !args.serverless
            && args.socket.is_none()
            && matches!(args.command, None | Some(Command::SelfDev { build: false })),
    ) {
        // This is a runtime switch, not a shared-server reload. The old
        // serverless process can still be serving another attached window.
        if args.command.is_some() {
            crate::env::set_var(selfdev::CLIENT_SELFDEV_ENV, "1");
        }
        server::use_local_resume_socket();
        spawn_owned_server_with_announce(&args.provider, None, None, false)
            .await
            .context("F2 could not start the local daemon. No continuation was sent")?;
        return tui_launch::run_tui_client(tui_launch::TuiLaunchOptions {
            resume_session: args.resume,
            local_resume_from: Some(owner),
            ..Default::default()
        })
        .await;
    }
    // Only consider the inherited interactive --serverless --socket pin.
    // Do this before setting runtime defaults or self-dev loading/saving a
    // session. A failed guard after selection must not fall back to either.
    #[cfg(target_os = "linux")]
    if args.serverless
        && !args.no_serverless
        && matches!(args.command, None | Some(Command::SelfDev { build: false }))
        && args.serverless_host.is_none()
        && args.serverless_url.is_none()
        && args.remote_working_dir.is_none()
        && args.cwd.is_none()
        && args.provider == ProviderChoice::Auto
        && args.provider_profile.is_none()
        && args.model.is_none()
        && !args.fresh_spawn
        && !args.jarvis
        && !args.onboarding_sim
        && !args.update_sim
        && let (Some(socket), Some(sid)) = (args.socket.as_deref(), args.resume.as_deref())
        && let Some(digest) = boxed_command(|| {
            daemon_pool::select_for_reload(
                std::path::Path::new(socket),
                sid,
                args.command.is_some(),
            )
        })
        .await?
    {
        if args.command.is_some() {
            crate::env::set_var(selfdev::CLIENT_SELFDEV_ENV, "1");
        }
        server_lifecycle::spawn_server_with_lifetime(
            &args.provider,
            None,
            None,
            None,
            server_lifecycle::ServerLifetime::ServerlessPool,
            false,
        )
        .await
        .context("Could not start the guarded serverless daemon. Nothing was sent")?;
        let conn =
            boxed_command(|| tui::backend::RemoteConnection::connect_relay_handoff(sid, digest))
                .await?;
        return tui_launch::run_tui_client(tui_launch::TuiLaunchOptions {
            resume_session: args.resume,
            initial_connection: Some(conn),
            ..Default::default()
        })
        .await;
    }
    if args.serverless {
        // Explicit cloud intent wins over a saved/inherited local runtime.
        crate::env::set_var("JCODE_SERVERLESS_RUNTIME", "serverless");
    }
    let headless_serverless_run =
        args.serverless && matches!(&args.command, Some(Command::Run { .. }));
    let mut background_serverless = false;
    if args.serverless && (args.socket.is_none() || headless_serverless_run) {
        if !headless_serverless_run && let Some(ssh_host) = args.serverless_host.as_deref() {
            let sock = ensure_serverless_runtime_tunnel(Some(ssh_host))?;
            args.socket = Some(sock);
        } else {
            let gateway_url = args
                .serverless_url
                .clone()
                .or_else(|| optional_env(crate::serverless_client::SERVERLESS_URL_ENV))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| crate::serverless_client::DEFAULT_SERVERLESS_URL.to_string());
            // Fail fast on the local precondition (no account token), but keep
            // the gateway round trip (~850ms when the grant cache misses) off
            // the critical path so the TUI renders immediately. Sessions run
            // on the local daemon, so nothing before first paint needs the
            // grant; the header picks up the grant env once it lands.
            #[cfg(unix)]
            let mobile_relay = matches!(
                &args.command,
                Some(Command::ApiBridge {
                    require_serverless_context: true,
                    ..
                })
            );
            #[cfg(not(unix))]
            let mobile_relay = false;
            let mobile_relay = mobile_relay
                || (headless_serverless_run
                    && optional_env("JCODE_SERVERLESS_VAULT_READ_ONLY").as_deref() == Some("1"));
            if !mobile_relay && crate::subscription_catalog::configured_api_key().is_none() {
                anyhow::bail!(
                    "No Jcode account token found. Sign in with `jcode login jcode` (or set JCODE_API_KEY) first."
                );
            }
            // Until the exchange identifies the tenant, keep a private address
            // for offline fallback. Bridges and headless runs stay private.
            let pool = args.socket.is_none()
                && matches!(args.command, None | Some(Command::SelfDev { build: false }));
            let pool_selfdev = pool
                && (selfdev::client_selfdev_requested()
                    || args.command.is_some()
                    || (!args.no_selfdev && build::is_jcode_repo(&std::env::current_dir()?)));
            if args.socket.is_none() {
                args.socket = Some(server::use_per_run_socket());
            }
            crate::startup_profile::mark("serverless_exchange_spawned");
            // Interactive launches run exchange and boot in the background so
            // the TUI paints immediately. API bridges await this same startup
            // before accepting clients.
            #[cfg(unix)]
            let interactive_background_boot = !headless_serverless_run
                && !matches!(&args.command, Some(Command::ApiBridge { .. }));
            #[cfg(not(unix))]
            let interactive_background_boot = !headless_serverless_run;
            let provider = args.provider;
            let model = args.model.clone();
            let provider_profile = args.provider_profile.clone();
            let startup = async move {
                let started = std::time::Instant::now();
                let attempt = || async {
                    tokio::time::timeout(SERVERLESS_EXCHANGE_TIMEOUT, async {
                        let provider = provider.as_arg_value();
                        if mobile_relay {
                            crate::serverless_client::bootstrap_mobile_relay(&gateway_url, provider)
                                .await
                        } else {
                            crate::serverless_client::bootstrap_serverless_tui_env(
                                &gateway_url,
                                provider,
                            )
                            .await
                        }
                    })
                    .await
                    .map_err(|_| anyhow::anyhow!("timed out reaching {gateway_url}"))
                    .and_then(|result| result)
                    .context("serverless grant exchange failed")
                };
                // Spotty networks: wait (event-based) for connectivity and
                // retry briefly before falling back to a local runtime.
                let deadline = started + SERVERLESS_EXCHANGE_NETWORK_WAIT;
                let mut exchange = attempt().await;
                while let Err(error) = &exchange {
                    if !serverless_exchange_network_error(error)
                        || std::time::Instant::now() >= deadline
                    {
                        break;
                    }
                    crate::logging::warn(&format!(
                        "serverless exchange hit a network error, waiting for connectivity: {error:#}"
                    ));
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    let wait = async {
                        if crate::network_retry::is_probably_online().await {
                            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        } else {
                            crate::network_retry::wait_until_probably_online().await;
                        }
                    };
                    if tokio::time::timeout(remaining, wait).await.is_err() {
                        break;
                    }
                    exchange = attempt().await;
                }
                if let Err(error) = exchange {
                    if !interactive_background_boot {
                        return Err(error);
                    }
                    // Offline or gateway unreachable: keep the session usable
                    // by falling back to a plain local runtime on the same
                    // per-run socket instead of leaving the TUI with no server.
                    crate::logging::warn(&format!(
                        "serverless unavailable, falling back to local runtime: {error:#}"
                    ));
                    crate::serverless_client::clear_serverless_env();
                    crate::env::remove_var("JCODE_MOBILE_GRANT_B64");
                    crate::env::set_var(
                        "JCODE_SERVERLESS_FALLBACK_NOTICE",
                        if serverless_exchange_network_error(&error) {
                            "⚠ Could not reach Jcode serverless (network unavailable). This session is running locally."
                        } else {
                            "⚠ Jcode serverless is unavailable right now. This session is running locally."
                        },
                    );
                    spawn_owned_server_with_announce(
                        &provider,
                        model.as_deref(),
                        provider_profile.as_deref(),
                        false,
                    )
                    .await
                    .context("local fallback server failed to start")?;
                    return Ok(());
                }
                crate::logging::info(&format!(
                    "[TIMING] serverless grant ready: {}ms",
                    started.elapsed().as_millis()
                ));
                // Headless turns run through the gateway provider in-process.
                // Do not boot a daemon unless a tool explicitly needs one.
                if pool {
                    if pool_selfdev {
                        crate::env::set_var("JCODE_DEBUG_CONTROL", "1");
                    }
                    // The TUI confirms --model on the actual session fork,
                    // which may have a different saved route on resume.
                    daemon_pool::select(provider.as_arg_value())?;
                    server_lifecycle::spawn_server_with_lifetime(
                        &provider,
                        None,
                        provider_profile.as_deref(),
                        None,
                        server_lifecycle::ServerLifetime::ServerlessPool,
                        false,
                    )
                    .await
                    .context("shared serverless daemon failed to start")?;
                } else if !headless_serverless_run {
                    // Interactive launches boot this after the TUI owns the
                    // terminal, so a stderr notice would be drawn over it.
                    spawn_owned_server_with_announce(
                        &provider,
                        model.as_deref(),
                        provider_profile.as_deref(),
                        !interactive_background_boot,
                    )
                    .await
                    .context("serverless server failed to start")?;
                }
                crate::logging::info(&format!(
                    "[TIMING] serverless runtime ready: {}ms",
                    started.elapsed().as_millis()
                ));
                Ok::<_, anyhow::Error>(())
            };
            // API bridges and headless runs have no first-paint requirement.
            // Await gateway readiness and propagate errors before accepting any
            // inference work. Never race bootstrap with a local initializer.
            if !interactive_background_boot {
                await_serverless_startup(startup).await?;
            } else {
                background_serverless = true;
                crate::server_spawn::BACKGROUND_STARTUP.begin();
                let startup = Box::pin(startup);
                tokio::spawn(async move {
                    let result = server_lifecycle::terminal_startup(pool, startup).await;
                    if let Err(error) = &result {
                        crate::logging::warn(&format!("serverless startup failed: {error:#}"));
                    }
                    crate::server_spawn::BACKGROUND_STARTUP.finish(result);
                });
            }
        }
    }
    match args.command {
        Some(Command::Mcp { action }) => super::mcp::run(action).await?,
        Some(Command::Serve {
            temporary_server,
            owner_pid,
            temp_idle_timeout_secs,
            server_name,
        }) => {
            let serve_start = Instant::now();
            let socket = server::socket_path();
            if daemon_pool::is_pool_path(&socket) {
                anyhow::ensure!(
                    temporary_server
                        && owner_pid.is_none()
                        && daemon_pool::selected(&socket)
                        && jcode_env::var(crate::serverless_client::SERVERLESS_GRANT_ENV)
                            .is_ok_and(|v| !v.trim().is_empty()),
                    "Reserved serverless daemon socket. Start a serverless client instead."
                );
            }
            crate::session::enable_daemon_snapshot_sharing();
            crate::agent::enable_daemon_tool_sharing();
            crate::env::set_var("JCODE_NON_INTERACTIVE", "1");
            if temporary_server {
                server::configure_temporary_server(owner_pid, temp_idle_timeout_secs);
            } else if !server::restore_legacy_server_lifetime(&server::socket_path()) {
                // Clients that never launch the TUI (Jcode Desktop, SDK, headless)
                // still talk to this daemon, so start the macOS menu bar session
                // indicator here too, not only on interactive TUI launches.
                commands::ensure_menubar_helper_running();
            }
            let provider_start = Instant::now();
            let provider =
                provider_init::init_provider_for_serve(&args.provider, args.model.as_deref())
                    .await?;
            let provider_ms = provider_start.elapsed().as_millis();
            let server_new_start = Instant::now();
            let server = server::Server::new_with_name(provider, server_name);
            let server_new_ms = server_new_start.elapsed().as_millis();
            crate::logging::info(&format!(
                "[TIMING] serve bootstrap: provider_init={}ms, server_new={}ms, before_run={}ms",
                provider_ms,
                server_new_ms,
                serve_start.elapsed().as_millis()
            ));
            server.run().await?;
        }
        Some(Command::Acp) => {
            acp::run_acp_command(
                args.provider,
                args.model.clone(),
                args.provider_profile.clone(),
                args.tool_profile.is_some(),
            )
            .await?;
        }
        Some(Command::Connect) => {
            tui_launch::run_client().await?;
        }
        #[cfg(unix)]
        Some(Command::ApiBridge {
            api_socket,
            stdio,
            cleanup_on_eof,
            require_serverless_context,
        }) => {
            validate_serverless_context_guard(require_serverless_context, args.serverless)?;
            if stdio || args.serverless {
                if stdio {
                    crate::env::set_var("JCODE_NON_INTERACTIVE", "1");
                }
                // Explicit sockets and SSH tunnels must also fail closed:
                // absence of a remote daemon never permits local inference.
                prepare_api_daemon(
                    args.serverless,
                    server_is_running(),
                    spawn_server(
                        &args.provider,
                        args.model.as_deref(),
                        args.provider_profile.as_deref(),
                    ),
                )
                .await?;
            }
            if stdio {
                jcode_harness_api_server::run_bridge_stdio_with_cleanup(
                    jcode_harness_api_server::legacy_socket_path(),
                    cleanup_on_eof,
                )
                .await?;
                return Ok(());
            }
            // The daemon must be up for the bridge to translate onto, and a
            // user running this to try the SDK has usually never started one.
            // Starting it here turns "connection refused, good luck" into a
            // working socket.
            //
            // Local mode is best-effort: a spawn can legitimately fail while a
            // usable daemon exists (another build already holds the runtime
            // dir, say). Aborting then would leave the SDK with no endpoint
            // over a daemon that was fine, so report and listen anyway. If the
            // daemon really is absent, per-client dials fail with a message
            // naming the socket, which is the smaller and more accurate error.
            if !args.serverless
                && let Err(error) = spawn_server(
                    &args.provider,
                    args.model.as_deref(),
                    args.provider_profile.as_deref(),
                )
                .await
            {
                eprintln!("api-bridge: could not start the jcode server: {error:#}");
                eprintln!("api-bridge: continuing; an already-running server will still be used");
            }
            let api_socket = api_socket
                .map(std::path::PathBuf::from)
                .unwrap_or_else(jcode_harness_api_server::api_socket_path);
            // The global `--socket` (and `JCODE_SOCKET`) already selects the
            // daemon socket; `set_socket_path` exported it during startup.
            let legacy_socket = jcode_harness_api_server::legacy_socket_path();
            jcode_harness_api_server::run_bridge(api_socket, legacy_socket).await?;
        }
        Some(Command::Server { action }) => match action {
            #[cfg(unix)]
            ServerCommand::Stdio => {
                crate::env::set_var("JCODE_NON_INTERACTIVE", "1");
                tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    spawn_server_with_executable(
                        &args.provider,
                        args.model.as_deref(),
                        args.provider_profile.as_deref(),
                        Some(std::env::current_exe()?),
                    ),
                )
                .await
                .map_err(|_| {
                    anyhow::anyhow!("server stdio: timed out starting the remote daemon")
                })??;
                super::ssh_transport::run_stdio(server::socket_path()).await?;
            }
            ServerCommand::Start { json } => {
                spawn_server(
                    &args.provider,
                    args.model.as_deref(),
                    args.provider_profile.as_deref(),
                )
                .await?;
                if json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "status": "running",
                        })
                    );
                } else {
                    println!("Jcode server is running.");
                }
            }
            ServerCommand::Share { .. } => unreachable!("share is handled before bootstrap"),
            #[cfg(target_os = "linux")]
            ServerCommand::Laptop { .. } => unreachable!("laptop is handled before bootstrap"),
            ServerCommand::ExecWorker {
                connect,
                session,
                grant,
                workdir,
                env_name,
                persist,
            } => {
                crate::env::set_var("JCODE_NON_INTERACTIVE", "1");
                if let Some(name) = env_name {
                    crate::env::set_var(crate::tool::remote_exec::ENV_NAME_ENV, name);
                }
                if let Some(addr) = connect {
                    let session_id = session
                        .ok_or_else(|| anyhow::anyhow!("--session is required with --connect"))?;
                    let explicit_grant = grant.or_else(|| optional_env("JCODE_TENANT_GRANT"));
                    loop {
                        // Without an explicit grant, mint one from the signed-in
                        // Jcode account (same tenant as the session owner).
                        let grant_token = match &explicit_grant {
                            Some(g) => g.clone(),
                            None => {
                                let token = crate::subscription_catalog::configured_api_key()
                                    .ok_or_else(|| {
                                        anyhow::anyhow!(
                                            "--grant (or JCODE_TENANT_GRANT) is required with --connect unless signed in (`jcode account login`)"
                                        )
                                    })?;
                                crate::serverless_client::exchange_grant(
                                    &addr,
                                    &token,
                                    "anthropic",
                                    Default::default(),
                                )
                                .await?
                                .grant
                            }
                        };
                        let result = crate::tool::remote_exec::connect_worker_to_gateway(
                            &addr,
                            &session_id,
                            &grant_token,
                            workdir.as_deref(),
                        )
                        .await;
                        if !persist {
                            result?;
                            break;
                        }
                        match result {
                            Ok(()) => eprintln!("execution worker disconnected; reconnecting"),
                            Err(error) => eprintln!("execution worker error: {error:#}; retrying"),
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    }
                } else {
                    crate::tool::remote_exec::run_worker_stdio().await?;
                }
            }
            ServerCommand::ServerlessGateway {
                bind,
                storage_root,
                auth_proxy,
            } => {
                let bind_addr: std::net::SocketAddr = bind
                    .or_else(|| optional_env("JCODE_GATEWAY_BIND"))
                    .unwrap_or_else(|| "0.0.0.0:8788".to_string())
                    .parse()
                    .context("invalid gateway bind address")?;
                let storage_root = storage_root
                    .or_else(|| {
                        jcode_env::var_os("JCODE_GATEWAY_STORAGE_ROOT")
                            .map(std::path::PathBuf::from)
                    })
                    .unwrap_or_else(|| std::path::PathBuf::from("/var/lib/jcode-serverless"));
                let proxy_endpoint = auth_proxy
                    .or_else(|| optional_env("JCODE_AUTH_PROXY_URL"))
                    .unwrap_or_else(|| "http://127.0.0.1:8787".to_string());
                let signing_key = crate::serverless::SecretString::new(
                    jcode_env::var("JCODE_PROXY_SIGNING_KEY")
                        .context("JCODE_PROXY_SIGNING_KEY is required")?,
                );
                let signer = crate::serverless::auth_proxy::TenantGrantSigner::new(signing_key);
                let provider_factory = crate::serverless_runtime::byok_provider_factory();
                let gw = crate::serverless_runtime::start_agent_gateway(
                    bind_addr,
                    storage_root,
                    proxy_endpoint,
                    signer,
                    provider_factory,
                )
                .await?;
                eprintln!(
                    "jcode serverless-gateway (agent runtime) listening on {}",
                    gw.addr()
                );
                tokio::signal::ctrl_c().await?;
            }
            ServerCommand::Keepalive => {
                run_server_keepalive(
                    &args.provider,
                    args.model.as_deref(),
                    args.provider_profile.as_deref(),
                )
                .await?;
            }
            ServerCommand::Promote { version, json } => {
                commands::run_server_promote_command(version.as_deref(), json)?;
            }
            ServerCommand::Reload { force, json } => {
                commands::run_server_reload_command(force, json).await?;
            }
            ServerCommand::Stop { force, json } => {
                commands::run_server_stop_command(force, json).await?;
            }
        },
        Some(Command::Run {
            effort,
            message,
            video,
            json,
            ndjson,
        }) => {
            register_on_demand_server_spawner_for_run(
                args.provider,
                args.model.clone(),
                args.provider_profile.clone(),
            );
            commands::run_single_message_command(
                &args.provider,
                args.model.as_deref(),
                args.resume.as_deref(),
                effort.as_deref(),
                commands::RunPrompt::load(message, &video)?,
                json,
                ndjson,
            )
            .await?;
        }
        Some(Command::Login {
            provider: login_provider,
            account,
            no_browser,
            print_auth_url,
            callback_url,
            auth_code,
            json,
            complete,
            flow_id,
            cancel,
            no_validate,
            device_code,
            google,
            api_base,
            api_key,
            api_key_env,
            region,
        }) => {
            let mut options = login::LoginOptions {
                no_browser,
                print_auth_url,
                callback_url,
                auth_code,
                json,
                complete,
                flow_id,
                cancel,
                no_validate,
                device_code,
                openai_compatible_api_base: api_base,
                openai_compatible_api_key: api_key,
                openai_compatible_api_key_env: api_key_env,
                openai_compatible_default_model: args.model.clone(),
                region,
                ..Default::default()
            };
            google.apply(&mut options)?;
            login::run_login(
                &login_provider.unwrap_or(args.provider),
                account.as_deref(),
                options,
            )
            .await?;
        }
        Some(Command::Account { action }) => match action {
            super::args::AccountCommand::Login { no_browser } => {
                account::run_login(no_browser).await?
            }
            super::args::AccountCommand::Status { json } => account::run_status(json).await?,
            super::args::AccountCommand::Manage => account::run_manage()?,
            super::args::AccountCommand::Logout => account::run_logout().await?,
        },
        Some(Command::Mobile { action }) => account::run_mobile(action).await?,
        Some(Command::Repl) => {
            let (provider, registry) =
                provider_init::init_provider_and_registry(&args.provider, args.model.as_deref())
                    .await?;
            let mut agent = agent::Agent::new(provider, registry);
            agent.repl().await?;
        }
        Some(Command::Update {
            channel,
            prerelease,
            stable,
            set_channel_only,
        }) => {
            let resolved_channel = if prerelease {
                Some("preview")
            } else if stable {
                Some("stable")
            } else {
                channel.as_deref()
            };
            hot_exec::run_update(resolved_channel, set_channel_only)?;
        }
        Some(Command::Version { json }) => {
            commands::run_version_command(json)?;
        }
        Some(Command::Usage { json }) => {
            commands::run_usage_command(json).await?;
        }
        Some(Command::Telemetry(action)) => super::telemetry::run(action)?,
        Some(Command::SelfDev { build }) => {
            selfdev::run_self_dev(build, args.resume, background_serverless, args.model).await?;
        }
        Some(Command::Debug {
            command,
            arg,
            session,
            socket,
            wait,
        }) => {
            debug::run_debug_command(&command, &arg, session, socket, wait).await?;
        }
        Some(Command::Auth(subcmd)) => match subcmd {
            AuthCommand::Import { .. } => unreachable!("auth import handled before bootstrap"),
            AuthCommand::Status { json } => commands::run_auth_status_command(json)?,
            AuthCommand::Doctor {
                provider,
                validate,
                json,
            } => {
                let provider_arg = auth_doctor_provider_arg(provider.as_deref(), &args.provider);
                commands::run_auth_doctor_command(provider_arg, validate, json).await?
            }
        },
        Some(Command::Provider(subcmd)) => match subcmd {
            ProviderCommand::List { json } => {
                commands::run_provider_list_command(json)?;
            }
            ProviderCommand::Current { json } => {
                commands::run_provider_current_command(&args.provider, args.model.as_deref(), json)
                    .await?;
            }
            ProviderCommand::Add {
                name,
                base_url,
                model,
                context_window,
                api_key_env,
                api_key,
                api_key_stdin,
                no_api_key,
                auth,
                auth_header,
                env_file,
                set_default,
                overwrite,
                provider_routing,
                model_catalog,
                json,
            } => {
                commands::run_provider_add_command(commands::ProviderAddOptions {
                    name,
                    base_url,
                    model,
                    context_window,
                    api_key_env,
                    api_key,
                    api_key_stdin,
                    no_api_key,
                    auth,
                    auth_header,
                    env_file,
                    set_default,
                    overwrite,
                    provider_routing,
                    model_catalog,
                    json,
                })?;
            }
        },
        Some(Command::Memory(subcmd)) => {
            commands::run_memory_command(map_memory_subcommand(subcmd)).await?;
        }
        Some(Command::Session(subcmd)) => match subcmd {
            SessionCommand::Rename {
                session,
                name,
                clear,
                json,
            } => commands::run_session_rename_command(&session, name.as_deref(), clear, json)?,
        },
        Some(Command::Ambient(subcmd)) => {
            boxed_command(|| commands::run_ambient_command(map_ambient_subcommand(subcmd))).await?;
        }
        Some(Command::Cloud(CloudCommand::Sessions { action })) => {
            commands::run_cloud_command(commands::CloudSubcommand::Sessions(
                map_cloud_sessions_subcommand(action),
            ))?;
        }
        Some(Command::Cloud(subcmd)) => {
            super::cloud_move::run_cli(subcmd)?;
        }
        Some(Command::Pair { list, revoke }) => {
            commands::run_pair_command(list, revoke)?;
        }
        Some(Command::Permissions) => {
            tui::permissions::run_permissions()?;
        }
        Some(Command::Transcript {
            text,
            mode,
            session,
        }) => {
            commands::run_transcript_command(text, map_transcript_mode(mode), session).await?;
        }
        Some(Command::Companion {
            status,
            no_voice,
            no_voice_waveform,
            no_voice_notifications,
            no_jarvis_fn_key,
            no_jarvis_fn_launch,
            no_open,
            no_spawn_terminal,
            no_lid,
            no_browser_updates,
        }) => {
            commands::run_companion_command(
                status,
                commands::CompanionFlags {
                    no_voice,
                    no_voice_waveform,
                    no_voice_notifications,
                    no_jarvis_fn_key,
                    no_jarvis_fn_launch,
                    no_open,
                    no_spawn_terminal,
                    no_lid,
                    no_browser_updates,
                },
            )
            .await?;
        }
        Some(Command::Dictate { r#type }) => {
            commands::run_dictate_command(r#type).await?;
        }
        Some(Command::SetupHotkey {
            listen_macos_hotkey,
            notify_cli_launch,
            listen_windows_hotkey,
            uninstall,
        }) => {
            setup_hints::run_setup_hotkey(
                listen_macos_hotkey,
                listen_windows_hotkey,
                uninstall,
                notify_cli_launch.as_deref(),
            )?;
        }
        Some(Command::SetupLauncher) => {
            setup_hints::run_setup_launcher()?;
        }
        Some(Command::Browser { action, browser }) => {
            commands::run_browser(&action, browser.as_deref()).await?;
        }
        Some(Command::Replay {
            session,
            swarm,
            export,
            speed,
            timeline,
            auto_edit,
            video,
            cols,
            rows,
            fps,
            centered,
            no_centered,
        }) => {
            let centered_override = if centered {
                Some(true)
            } else if no_centered {
                Some(false)
            } else {
                None
            };
            boxed_command(|| {
                tui_launch::run_replay_command(
                    &session,
                    swarm,
                    export,
                    auto_edit,
                    speed,
                    timeline.as_deref(),
                    video.as_deref(),
                    cols,
                    rows,
                    fps,
                    centered_override,
                )
            })
            .await?;
        }
        Some(Command::Model(subcmd)) => match subcmd {
            ModelCommand::List {
                json,
                verbose,
                efforts,
            } => {
                commands::run_model_command(
                    &args.provider,
                    args.model.as_deref(),
                    json,
                    verbose,
                    efforts,
                )
                .await?;
            }
        },
        Some(Command::ProviderTestCoverage {
            provider_query,
            model_query,
            coverage_file,
            coverage_limit,
        }) => {
            let coverage_path = coverage_file.as_deref().map(std::path::Path::new);
            let colorize = std::io::stdout().is_terminal()
                && jcode_env::var_os("NO_COLOR").is_none()
                && jcode_env::var_os("JCODE_NO_COLOR").is_none();
            if let Some(provider) = provider_query {
                let model = model_query
                    .or_else(|| args.model.clone())
                    .unwrap_or_else(|| "*".to_string());
                let report = crate::live_tests::format_provider_test_coverage_report(
                    &provider,
                    &model,
                    coverage_path,
                );
                print_provider_test_coverage_report(&report, colorize);
            } else {
                let (coverage, path) = crate::live_tests::load_coverage(coverage_path)?;
                let summary = crate::live_tests::strict_live_provider_model_coverage_summary(
                    &coverage,
                    path.display().to_string(),
                );
                let report = crate::live_tests::format_strict_live_provider_model_coverage_summary(
                    &summary,
                    coverage_limit,
                );
                print_provider_test_coverage_report(&report, colorize);
            }
        }
        Some(Command::ProviderDoctor {
            provider,
            tier,
            json,
        }) => {
            crate::cli::provider_doctor::run_provider_doctor_command(
                &provider,
                args.model.as_deref(),
                &tier,
                json,
            )
            .await?;
        }
        Some(Command::AuthTest {
            login,
            all_configured,
            no_smoke,
            no_tool_smoke,
            prompt,
            json,
            output,
            coverage,
            context_audit,
            coverage_file,
            coverage_limit,
        }) => {
            if coverage {
                commands::run_auth_test_coverage_command(
                    json,
                    output.as_deref(),
                    coverage_file.as_deref(),
                    coverage_limit,
                )?;
            } else if context_audit {
                commands::run_auth_test_context_audit_command(
                    &args.provider,
                    all_configured,
                    json,
                    output.as_deref(),
                )
                .await?;
            } else {
                commands::run_auth_test_command(
                    &args.provider,
                    args.model.as_deref(),
                    login,
                    all_configured,
                    no_smoke,
                    no_tool_smoke,
                    prompt.as_deref(),
                    json,
                    output.as_deref(),
                )
                .await?;
            }
        }
        Some(Command::Restart { action }) => match action {
            RestartCommand::Save { auto_restore } => {
                commands::run_restart_save_command(auto_restore).await?
            }
            RestartCommand::Restore => commands::run_restart_restore_command()?,
            RestartCommand::Status => commands::run_restart_status_command()?,
            RestartCommand::Clear => commands::run_restart_clear_command()?,
        },
        Some(Command::Menubar { ensure, once, json }) => {
            if ensure {
                commands::ensure_menubar_helper_running();
            } else {
                commands::run_menubar_command(once, json)?;
            }
        }
        None => run_default_command(args, background_serverless).await?,
    }

    Ok(())
}

/// Transport for `--provider-profile <name>` (issue #1560: this used to force
/// OpenAI-compatible unconditionally). Anthropic-compatible profiles go
/// through `Auto`, the same path as `default_provider = "<name>"`: the env
/// applied by `apply_named_provider_profile_env` already selects the
/// Anthropic Messages runtime with the profile's base URL and auth, while
/// `AnthropicApi` would pin an Anthropic API-key credential the profile may
/// not have (e.g. `auth = "none"`).
#[path = "dispatch/named_profiles.rs"]
mod named_profiles;
use named_profiles::provider_choice_for_named_profile;
#[cfg(test)]
use named_profiles::provider_choice_for_named_profile_in;

fn ensure_serverless_runtime_tunnel(host_override: Option<&str>) -> Result<String> {
    const LOCAL_SOCK: &str = "/tmp/jcode-runtime-1.sock";
    const REMOTE_SOCK: &str = "/tmp/jcode-runtime-1.sock";
    const WORKER_PORT: u16 = 19788;
    const DEFAULT_HOST: &str = "ubuntu@18.234.83.103";

    // 1. Ensure local exec-worker TCP bridge is listening on 127.0.0.1:19788.
    if std::net::TcpStream::connect(("127.0.0.1", WORKER_PORT)).is_err() {
        let home = jcode_env::var("HOME").unwrap_or_else(|_| "/home/jeremy".to_string());
        let bridge = std::path::PathBuf::from(&home).join(".local/bin/jcode-local-exec-bridge.py");
        if bridge.exists() {
            if let Err(error) = jcode_env::command("python3")
                .arg(&bridge)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                crate::logging::warn(&format!("Cannot start local execution bridge: {error}"));
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }

    // 2. Ensure SSH tunnel to runtime-1 is forwarding the Unix socket + reverse worker port.
    #[cfg(unix)]
    let tunnel_alive = std::os::unix::net::UnixStream::connect(LOCAL_SOCK).is_ok();
    #[cfg(not(unix))]
    let tunnel_alive = false;

    if !tunnel_alive {
        if let Err(error) = std::fs::remove_file(LOCAL_SOCK)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error).context("Cannot remove stale serverless tunnel socket");
        }
        let env_host = optional_env("JCODE_SERVERLESS_HOST");
        let host = host_override
            .or(env_host.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(DEFAULT_HOST);
        let status = jcode_env::command("ssh")
            .args([
                "-fN",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "ServerAliveInterval=30",
                "-L",
                &format!("{LOCAL_SOCK}:{REMOTE_SOCK}"),
                "-R",
                &format!("{WORKER_PORT}:127.0.0.1:{WORKER_PORT}"),
                host,
            ])
            .status()
            .with_context(|| format!("failed to start SSH tunnel to serverless runtime {host}"))?;
        if !status.success() {
            anyhow::bail!("SSH tunnel to serverless runtime {host} exited with {status}");
        }
    }

    Ok(LOCAL_SOCK.to_string())
}

fn auth_doctor_provider_arg<'a>(
    positional_provider: Option<&'a str>,
    global_provider: &'a ProviderChoice,
) -> Option<&'a str> {
    positional_provider.or_else(|| {
        if *global_provider == ProviderChoice::Auto {
            None
        } else {
            Some(global_provider.as_arg_value())
        }
    })
}

mod resume;
use resume::resolve_resume_arg;
#[cfg(test)]
use resume::{ResumeResolutionFailureAction, resolve_resume_id, resume_resolution_failure_action};

mod subcommand_mapping;
use subcommand_mapping::*;

async fn run_default_command(args: Args, serverless_pending: bool) -> Result<()> {
    startup_profile::mark("run_main_none_branch");
    // The TUI's first frame reads the auth snapshot (welcome/onboarding gate).
    // Probe it now on a side thread so it overlaps the setup work below.
    crate::auth::AuthStatus::prewarm_fast_in_background();

    let explicit_provider_or_model = args.provider != ProviderChoice::Auto
        || args.model.is_some()
        || args.provider_profile.is_some();
    let explicit_tool_options = args.tool_profile.is_some()
        || args.tools.is_some()
        || args.disabled_tools.is_some()
        || args.disable_base_tools;
    if args.resume.is_none()
        && !explicit_provider_or_model
        && !explicit_tool_options
        && commands::maybe_run_pending_restart_restore_on_startup().await?
    {
        return Ok(());
    }

    let startup_hints = if args.fresh_spawn {
        None
    } else {
        // One-time: bake per-repo launch hotkeys from session history into config,
        // then reinstall so the new chords take effect. Scanning session history
        // can take a few hundred ms, so run it on a detached thread to keep it off
        // the first-frame critical path. It is gated by an `imported` flag, so it
        // does real work at most once and no-ops on every later launch.
        if std::io::IsTerminal::is_terminal(&std::io::stdin())
            && let Err(error) = std::thread::Builder::new()
                .name("launch-hotkey-bake".to_string())
                .spawn(|| {
                    if crate::config::Config::bake_launch_hotkeys_once() {
                        setup_hints::reinstall_launch_hotkeys_after_config_change();
                    }
                })
        {
            crate::logging::warn(&format!("Cannot start launch-hotkey migration: {error}"));
        }

        // Prefer existing setup hints (alignment/welcome/terminal nudges); only
        // surface the keybinding-conflict heads-up when nothing else is queued,
        // so we never clobber an early-launch tip. The conflict hint is
        // self-debouncing (shown once per distinct conflict set).
        setup_hints::maybe_show_setup_hints()
            .or_else(|| {
                setup_hints::maybe_show_keymap_conflict_hint(&crate::config::config().keybindings)
            })
            .or_else(setup_hints::maybe_show_glyph_safe_notice)
    };
    startup_profile::mark("setup_hints");

    // Best-effort: make sure the macOS menu bar session-count indicator is
    // running so it shows up automatically for every macOS user.
    commands::ensure_menubar_helper_running();

    if args.resume.is_none() {
        terminal::show_crash_resume_hint();
    }
    startup_profile::mark("crash_resume_hint");

    let cwd = std::env::current_dir()?;
    let in_jcode_repo = build::is_jcode_repo(&cwd);
    startup_profile::mark("is_jcode_repo");
    let already_in_selfdev = crate::cli::selfdev::client_selfdev_requested();

    // Record where this interactive launch happened so the system-wide launch
    // hotkeys can reopen jcode in the last project directory (Cmd+') and the
    // last jcode repo for self-dev (Cmd+Shift+'). Best-effort; ignored unless a
    // real TTY and not a fresh-spawn re-entry.
    if !args.fresh_spawn && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        let repo_dir = build::get_repo_dir();
        setup_hints::record_launch_dirs(&cwd, repo_dir.as_deref());
    }

    if in_jcode_repo && !already_in_selfdev && !args.no_selfdev {
        output::stderr_info("📍 Detected jcode repository - enabling self-dev mode");
        output::stderr_info("   Using shared server with self-dev session mode");
        output::stderr_info("   (use --no-selfdev to disable auto-detection)");
        output::stderr_blank_line();

        crate::env::set_var(selfdev::CLIENT_SELFDEV_ENV, "1");
        crate::cli::proctitle::set_initial_title(&args);
    }

    startup_profile::mark("client_mode_start");
    // Paint before the account exchange determines the final socket.
    let mut server_running = if serverless_pending {
        false
    } else if args.fresh_spawn {
        true
    } else {
        server_is_running().await
    };
    startup_profile::mark("server_check");

    if !server_running && !serverless_pending {
        server_running = wait_for_existing_reload_server("client startup").await;
    }

    if !server_running && !serverless_pending && jcode_env::var("JCODE_RESUMING").is_ok() {
        server_running = wait_for_resuming_server(
            "client startup without reload marker",
            std::time::Duration::from_secs(5),
        )
        .await;
    }

    let initial_model_spec = if serverless_pending {
        // The same model spec the gateway would have consumed at serve
        // startup now goes to this session's provider fork only.
        args.model.clone()
    } else if server_running {
        client_initial_model_spec(
            &args.provider,
            args.model.as_deref(),
            args.provider_profile.as_deref(),
        )
    } else {
        None
    };

    if server_running && explicit_provider_or_model && initial_model_spec.is_none() {
        output::stderr_info(
            "Server already running; provider-only flags without --model only apply when starting a new server.",
        );
        output::stderr_info(format!(
            "Current server settings control `/model`. Pass `--model <id>` or restart server to apply: --provider {}",
            args.provider.as_arg_value(),
        ));
    }

    if server_running && explicit_tool_options {
        output::stderr_info(
            "Server already running; tool flags only apply when starting a new server. Restart server or edit [tools] in config.toml to change the active toolset.",
        );
    }

    if !server_running && !serverless_pending {
        // No live server and no in-flight reload/resume. If a dead socket was
        // left behind by a crashed or upgraded daemon, reap it now so the spawn
        // below binds cleanly instead of wedging the client in a connect-retry
        // loop against a stale socket (issues #277/#291). This only removes a
        // socket that has no live listener AND whose daemon lock is free, so it
        // can never disturb a running server.
        if server::reap_stale_socket_if_dead(&server::socket_path()).await {
            output::stderr_info("Removed a stale jcode socket from a previous server.");
        }
        // Dead servers leave their registry entries behind, the Windows analog
        // of a stale socket file (issue #1887). Prune them before the spawn so
        // this cannot race the new server's own registration.
        if let Ok(mut registry) = crate::registry::ServerRegistry::load().await
            && let Err(error) = registry.cleanup_stale().await
        {
            crate::logging::warn(&format!(
                "Cannot clean stale server registry entries: {error}"
            ));
        }

        maybe_prompt_server_bootstrap_login(&args.provider).await?;
        spawn_server(
            &args.provider,
            args.model.as_deref(),
            args.provider_profile.as_deref(),
        )
        .await?;
    }

    startup_profile::mark("pre_tui_client");
    if jcode_env::var("JCODE_RESUMING").is_err() && server_running {
        output::stderr_info("Connecting to server...");
    }
    tui_launch::run_tui_client(tui_launch::TuiLaunchOptions {
        resume_session: args.resume,
        initial_connection: None,
        local_resume_from: None,
        startup_hints,
        server_spawning: !server_running,
        fresh_spawn: args.fresh_spawn,
        remote_working_dir: args.remote_working_dir,
        onboarding_sim: args.onboarding_sim,
        update_sim: args.update_sim,
        initial_model_spec,
    })
    .await?;

    Ok(())
}

fn client_initial_model_spec(
    provider: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
) -> Option<String> {
    let model = model.map(str::trim).filter(|m| !m.is_empty())?;
    Some(provider.startup_model_spec(model, provider_profile))
}

fn print_provider_test_coverage_report(report: &str, colorize: bool) {
    if colorize {
        print!(
            "{}",
            crate::live_tests::colorize_provider_test_coverage_output(report)
        );
    } else {
        print!("{}", report);
    }
}

mod server_lifecycle;
#[cfg(unix)]
use server_lifecycle::prepare_api_daemon;
#[cfg(test)]
use server_lifecycle::{
    ServerLifetime, serve_subcommand_args, server_is_running_at,
    should_detect_cli_bootstrap_credentials, wait_for_reloading_server,
};
use server_lifecycle::{
    await_serverless_startup, register_on_demand_server_spawner_for_run, run_server_keepalive,
    spawn_owned_server_with_announce, spawn_server_with_executable,
    wait_for_existing_reload_server,
};
pub(crate) use server_lifecycle::{
    maybe_prompt_server_bootstrap_login, server_is_running, spawn_server, wait_for_resuming_server,
};
#[cfg(all(test, unix))]
use server_lifecycle::{spawn_lock_path, try_acquire_spawn_lock};

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod dispatch_tests;

/// Whether a launch should opt into serverless because the user's default
/// (`features.serverless` or `JCODE_SERVERLESS`) is on. An explicit
/// `--no-serverless` always wins over the default.
pub(crate) use crate::session_policy::should_default_to_serverless;

/// How long an interactive launch waits on the gateway before falling back to
/// a local runtime. Kept well under the overall startup timeout.
const SERVERLESS_EXCHANGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
/// Total time to wait out a network outage before falling back locally.
const SERVERLESS_EXCHANGE_NETWORK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Transport-level failure (timeout, DNS, connect, reset), not a gateway answer.
fn serverless_exchange_network_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.to_string().starts_with("timed out reaching ")
            || cause
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.status().is_none() && !e.is_builder())
            || crate::network_retry::classify_network_interruption(cause).is_some()
    })
}

fn serverless_default_enabled() -> bool {
    match optional_env("JCODE_SERVERLESS") {
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off" | ""
        ),
        None => crate::config::Config::load()
            .features
            .serverless
            .unwrap_or(false),
    }
}

#[cfg(test)]
mod serverless_exchange_network_tests {
    use super::serverless_exchange_network_error;

    #[test]
    fn timeouts_are_network_errors_but_gateway_answers_are_not() {
        let timeout = anyhow::anyhow!("timed out reaching https://runtime.jcode.sh")
            .context("serverless grant exchange failed");
        assert!(serverless_exchange_network_error(&timeout));
        let denied = anyhow::anyhow!("401 Unauthorized: invalid token")
            .context("serverless grant exchange failed");
        assert!(!serverless_exchange_network_error(&denied));
    }
}
