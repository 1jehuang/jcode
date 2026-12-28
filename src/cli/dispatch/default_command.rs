//! Interactive startup when no CLI subcommand was supplied.
use super::*;

pub(super) async fn run_default_command(args: Args, serverless_pending: bool) -> Result<()> {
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
        )?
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
