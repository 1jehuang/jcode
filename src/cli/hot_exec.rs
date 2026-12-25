use anyhow::Result;
use std::process::Command as ProcessCommand;

pub use crate::session_rebuild::{hot_rebuild, spawn_background_session_rebuild};

use crate::{build, tui::RunResult, update};

/// Re-exec must carry both the overlay (including cleared inherited runtime
/// credentials) and an explicit mode so startup defaults cannot change it.
fn reexec_command(exe: &std::path::Path) -> ProcessCommand {
    let mut cmd = jcode_env::command(exe);
    cmd.arg(crate::serverless_client::reexec_runtime_arg());
    let socket = crate::server::socket_path();
    if crate::serverless_client::daemon_pool::selected(&socket) {
        // Resume the same session on the same relay, even if login defaults
        // or the gateway's initial provider have since changed.
        cmd.arg("--socket").arg(socket);
    }
    cmd
}

pub fn has_requested_action(run_result: &RunResult) -> bool {
    run_result.reload_session.is_some()
        || run_result.rebuild_session.is_some()
        || run_result.update_session.is_some()
        || run_result.restart_session.is_some()
        || run_result.restart_local_session.is_some()
        || run_result.hibernate_session.is_some()
}

pub fn execute_requested_action(run_result: &RunResult) -> Result<()> {
    if let Some(ref reload_session_id) = run_result.reload_session {
        hot_reload(reload_session_id)?;
    }

    if let Some(ref rebuild_session_id) = run_result.rebuild_session {
        hot_rebuild(rebuild_session_id)?;
    }

    if let Some(ref update_session_id) = run_result.update_session {
        hot_update(update_session_id)?;
    }

    if let Some(ref id) = run_result.restart_local_session {
        hot_restart(id, RestartMode::Local)?;
    } else if let Some(ref id) = run_result.restart_session {
        hot_restart(id, RestartMode::Preserve)?;
    }

    if let Some(ref session_id) = run_result.hibernate_session {
        let mut cmd = super::hibernate_wait::waiter_command(session_id)?;
        crate::logging::info("Hibernating: exec into idle waiter");
        let err = crate::platform::replace_process(&mut cmd);
        return Err(anyhow::anyhow!("Failed to exec hibernation waiter: {err}"));
    }

    Ok(())
}

enum RestartMode {
    Preserve,
    Local,
}

const LOCAL_RESUME_ENV: &str = "JCODE_LOCAL_RESUME";

/// Only the replacement client can consume the draft. Do not pass an
/// auto-continuation instruction to the daemon, its tools or a later launch.
pub(super) fn take_local_resume(session: Option<&str>, local: bool) -> Option<u32> {
    let marker = jcode_env::var_os(LOCAL_RESUME_ENV)?;
    crate::env::remove_var(LOCAL_RESUME_ENV);
    let Some((owner, target)) = marker.to_str().and_then(|s| s.split_once(':')) else {
        crate::logging::warn("Invalid local resume marker. Skipping continuation.");
        return None;
    };
    if !local || target.is_empty() || Some(target) != session {
        return None;
    }
    match owner.parse::<std::num::NonZeroU32>() {
        Ok(pid) => Some(pid.get()),
        Err(err) => {
            crate::logging::warn(&format!("Invalid local resume owner PID: {err}"));
            None
        }
    }
}

fn restart_command(
    exe: &std::path::Path,
    session_id: &str,
    mode: RestartMode,
    is_selfdev: bool,
) -> ProcessCommand {
    let mut cmd = match mode {
        RestartMode::Preserve => reexec_command(exe),
        RestartMode::Local => {
            let mut cmd = jcode_env::command(exe);
            // --no-serverless clears session state at startup, but socket_path()
            // still honors JCODE_SOCKET ahead of the runtime directory default.
            for key in crate::serverless_client::SERVERLESS_SESSION_ENV {
                cmd.env_remove(key);
            }
            cmd.env_remove("JCODE_SOCKET")
                .env_remove("JCODE_PER_RUN_SERVER_OWNER_PID")
                .env_remove("JCODE_SERVERLESS")
                .env_remove("JCODE_SERVERLESS_HOST")
                .env_remove("JCODE_RELOAD_FAST_START")
                .env(
                    LOCAL_RESUME_ENV,
                    format!("{}:{session_id}", std::process::id()),
                )
                .arg("--no-serverless");
            cmd
        }
    };
    if is_selfdev {
        cmd.arg("self-dev");
    }
    cmd.env("JCODE_RESUMING", "1")
        .arg("--resume")
        .arg(session_id)
        .args(crate::tui::jarvis::reexec_args());
    cmd
}

fn hot_restart(session_id: &str, mode: RestartMode) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let exe = std::env::current_exe()?;
    let is_selfdev = crate::cli::selfdev::client_selfdev_requested();
    crate::logging::info(&format!("Restarting with current binary: {:?}", exe));
    let mut cmd = restart_command(&exe, session_id, mode, is_selfdev);
    cmd.current_dir(cwd);
    let err = crate::platform::replace_process(&mut cmd);

    Err(anyhow::anyhow!("Failed to exec {:?}: {}", exe, err))
}

pub fn hot_reload(session_id: &str) -> Result<()> {
    let cwd = std::env::current_dir()?;

    crate::env::set_var("JCODE_RESUMING", "1");

    if let Ok(migrate_binary) = jcode_env::var("JCODE_MIGRATE_BINARY") {
        let binary_path = std::path::PathBuf::from(&migrate_binary);
        if binary_path.exists() {
            crate::logging::info("Migrating to stable binary...");
            let mut cmd = reexec_command(&binary_path);
            cmd.arg("--resume")
                .arg(session_id)
                .args(crate::tui::jarvis::reexec_args())
                .arg("--no-update")
                .env_remove("JCODE_MIGRATE_BINARY")
                .current_dir(cwd);
            let err = crate::platform::replace_process(&mut cmd);
            return Err(anyhow::anyhow!("Failed to exec {:?}: {}", binary_path, err));
        } else {
            crate::logging::warn(&format!(
                "Migration binary not found at {:?}, falling back to local binary",
                binary_path
            ));
        }
    }

    let is_selfdev = crate::cli::selfdev::client_selfdev_requested();
    let (exe, _label) = build::preferred_reload_candidate(is_selfdev)
        .ok_or_else(|| anyhow::anyhow!("No reloadable binary found"))?;

    if let Ok(metadata) = std::fs::metadata(&exe) {
        let age = metadata
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .map(|d| {
                let secs = d.as_secs();
                if secs < 60 {
                    format!("{} seconds ago", secs)
                } else if secs < 3600 {
                    format!("{} minutes ago", secs / 60)
                } else {
                    format!("{} hours ago", secs / 3600)
                }
            })
            .unwrap_or_else(|| "unknown".to_string());
        crate::logging::info(&format!("Reloading with binary built {}...", age));
    }

    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if !exe.exists() {
                continue;
            }
        }
        let mut cmd = reexec_command(&exe);
        if is_selfdev {
            cmd.arg("self-dev");
        }
        cmd.arg("--resume")
            .arg(session_id)
            .args(crate::tui::jarvis::reexec_args())
            // The server has already completed its handoff before the client
            // re-execs. Let the replacement client paint and accept input from
            // its startup stub immediately; the authoritative History payload
            // will repopulate the transcript after reconnect.
            .env("JCODE_RELOAD_FAST_START", "1")
            .current_dir(&cwd);
        let err = crate::platform::replace_process(&mut cmd);

        if err.kind() == std::io::ErrorKind::NotFound && attempt < 2 {
            crate::logging::warn(&format!(
                "exec attempt {} failed (ENOENT) for {:?}, retrying...",
                attempt + 1,
                exe
            ));
            continue;
        }
        return Err(anyhow::anyhow!("Failed to exec {:?}: {}", exe, err));
    }
    Err(anyhow::anyhow!(
        "Failed to exec {:?}: binary not found after retries",
        exe
    ))
}

pub fn hot_update(session_id: &str) -> Result<()> {
    let cwd = std::env::current_dir()?;

    super::output::print_centered("Checking for updates...");

    match update::check_for_update_blocking() {
        Ok(Some(release)) => {
            let current = jcode_build_meta::version();
            super::output::print_centered(&format!(
                "Update available: {} -> {}",
                current, release.tag_name
            ));
            super::output::print_centered(&format!("Downloading {}...", release.tag_name));

            match update::download_and_install_blocking_with_progress(&release, |progress| {
                super::output::print_centered(&format!(
                    "{} {}",
                    release.tag_name,
                    update::format_download_progress_bar(progress)
                ));
            }) {
                Ok(path) => {
                    super::output::print_centered(&format!("✓ Installed {}", release.tag_name));
                    reload_server_after_update("installed update");

                    let is_selfdev = crate::cli::selfdev::client_selfdev_requested();
                    let exe = build::client_update_candidate(is_selfdev)
                        .map(|(p, _)| p)
                        .unwrap_or(path);

                    super::output::print_centered(&format!(
                        "Restarting with session {}...",
                        session_id
                    ));

                    crate::env::set_var("JCODE_RESUMING", "1");

                    let mut cmd = reexec_command(&exe);
                    if is_selfdev {
                        cmd.arg("self-dev");
                    }
                    cmd.arg("--resume")
                        .arg(session_id)
                        .args(crate::tui::jarvis::reexec_args())
                        .arg("--no-update")
                        .current_dir(&cwd);
                    let err = crate::platform::replace_process(&mut cmd);
                    return Err(anyhow::anyhow!("Failed to exec {:?}: {}", exe, err));
                }
                Err(e) => {
                    super::output::print_centered(&format!(
                        "✗ Download failed: {}",
                        update::summarize_update_error(&format!("{:#}", e))
                    ));
                }
            }
        }
        Ok(None) => {
            if repair_stale_shared_server_after_update_check() {
                reload_server_after_update("repaired stale server target");
            }
            super::output::print_centered(&format!(
                "Already up to date ({})",
                jcode_build_meta::version()
            ));
        }
        Err(e) => {
            super::output::print_centered(&format!(
                "✗ Update check failed: {}",
                update::summarize_update_error(&format!("{:#}", e))
            ));
        }
    }

    crate::env::set_var("JCODE_RESUMING", "1");
    let exe = std::env::current_exe()?;
    let is_selfdev = crate::cli::selfdev::client_selfdev_requested();
    let mut cmd = reexec_command(&exe);
    if is_selfdev {
        cmd.arg("self-dev");
    }
    cmd.arg("--resume")
        .arg(session_id)
        .args(crate::tui::jarvis::reexec_args())
        .arg("--no-update")
        .current_dir(&cwd);
    let err = crate::platform::replace_process(&mut cmd);
    Err(anyhow::anyhow!("Failed to exec {:?}: {}", exe, err))
}

pub fn get_repo_dir() -> Option<std::path::PathBuf> {
    build::get_repo_dir()
}

/// Minimum interval between `git fetch` update probes across all jcode
/// processes. Every source-build client spawn used to fetch unconditionally,
/// so spawning N clients at once ran N concurrent `git fetch` + ssh sessions
/// against the remote. One probe per interval per machine is plenty; a marker
/// file's mtime coordinates it (same pattern as the session-backup pruner).
const UPDATE_FETCH_INTERVAL_SECS: u64 = 15 * 60;

fn claim_update_fetch_slot() -> bool {
    let Ok(base) = crate::storage::jcode_dir() else {
        // Cannot coordinate without a home dir; fall back to probing.
        return true;
    };
    let marker = base.join("update-fetch.stamp");
    if let Ok(metadata) = std::fs::metadata(&marker)
        && let Ok(modified) = metadata.modified()
        && let Ok(age) = std::time::SystemTime::now().duration_since(modified)
        && age.as_secs() < UPDATE_FETCH_INTERVAL_SECS
    {
        return false;
    }
    // Touch before fetching so a spawn burst collapses to ~one fetch.
    if let Err(error) = std::fs::write(&marker, b"1") {
        // Fetch anyway: skipping would report "up to date" from old refs forever.
        crate::logging::warn(&format!("Could not write {}: {error}", marker.display()));
    }
    true
}

/// `None` means this local checkout has no tracking branch, not a failed check.
pub fn check_for_updates() -> Result<Option<bool>> {
    let repo_dir =
        get_repo_dir().ok_or_else(|| anyhow::anyhow!("Could not find jcode source repository"))?;
    check_for_updates_in(&repo_dir, claim_update_fetch_slot)
}

pub(super) fn check_for_updates_in(
    repo_dir: &std::path::Path,
    claim_fetch: impl FnOnce() -> bool,
) -> Result<Option<bool>> {
    // Unlike @{u}, these commands distinguish a valid local branch without
    // tracking from an inaccessible repository or a broken upstream ref.
    let branch = source_update_git(repo_dir, &["rev-parse", "--symbolic-full-name", "HEAD"])?;
    if branch == "HEAD" {
        return Ok(None); // Detached source checkouts cannot be auto-updated either.
    }
    let upstream = source_update_git(repo_dir, &["for-each-ref", "--format=%(upstream)", &branch])?;
    if upstream.is_empty() {
        return Ok(None);
    }

    // Do not fetch or claim the shared throttle slot for an untracked branch.
    if claim_fetch() {
        source_update_git(repo_dir, &["fetch", "-q"])?;
    }
    // When another process claimed the slot, use the fresh-enough local refs.
    let behind = source_update_git(repo_dir, &["rev-list", "--count", "HEAD..@{u}"])?;
    let count: u64 = behind.parse()?;
    Ok(Some(count > 0))
}

fn source_update_git(repo_dir: &std::path::Path, args: &[&str]) -> Result<String> {
    use anyhow::Context;

    let output = ProcessCommand::new("git")
        .args(args)
        .current_dir(repo_dir)
        .output()
        .with_context(|| format!("Could not run git {}", args.join(" ")))?;
    if !output.status.success() {
        anyhow::bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

/// True when the source checkout has local commits that upstream lacks, so a
/// fast-forward pull (and therefore auto-update) can never succeed. Returns
/// `None` when the repo or upstream cannot be inspected.
pub fn local_commits_ahead_of_upstream() -> Option<bool> {
    let repo_dir = get_repo_dir()?;
    let ahead = ProcessCommand::new("git")
        .args(["rev-list", "--count", "@{u}..HEAD"])
        .current_dir(&repo_dir)
        .output()
        .ok()?;
    if !ahead.status.success() {
        return None;
    }
    let count: u32 = String::from_utf8_lossy(&ahead.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    Some(count > 0)
}

pub fn run_auto_update() -> Result<()> {
    use crate::bus::{Bus, BusEvent, UpdateStatus};

    let repo_dir =
        get_repo_dir().ok_or_else(|| anyhow::anyhow!("Could not find jcode repository"))?;

    update::run_git_pull_ff_only(&repo_dir, true)?;

    crate::logging::info("Building updated source version...");
    let build_output = ProcessCommand::new("cargo")
        .args(["build", "--release"])
        .current_dir(&repo_dir)
        .output()?;

    if !build_output.status.success() {
        let stderr = String::from_utf8_lossy(&build_output.stderr);
        let stdout = String::from_utf8_lossy(&build_output.stdout);
        if !stderr.trim().is_empty() {
            crate::logging::error(&format!("auto-update cargo stderr:\n{}", stderr.trim()));
        }
        if !stdout.trim().is_empty() {
            crate::logging::info(&format!("auto-update cargo stdout:\n{}", stdout.trim()));
        }
        anyhow::bail!("cargo build failed");
    }

    if let Err(e) = build::install_local_release(&repo_dir) {
        crate::logging::warn(&format!("auto-update install failed: {}", e));
    }

    let hash = ProcessCommand::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(&repo_dir)
        .output()?;
    let hash = String::from_utf8_lossy(&hash.stdout);
    let version = format!("main-{}", hash.trim());
    Bus::global().publish(BusEvent::UpdateStatus(UpdateStatus::Installed {
        version: version.clone(),
    }));

    // With a live TUI session, let the app reload gracefully (input line
    // saved, current turn finished, session resumed) instead of exec-ing over
    // the running interface, which visibly resets the screen.
    if let Some(session_id) = crate::get_current_session() {
        use crate::bus::{ClientMaintenanceAction, SessionUpdateStatus};
        crate::logging::info(&format!(
            "Updated to {}. Requesting graceful session reload...",
            version
        ));
        Bus::global().publish(BusEvent::SessionUpdateStatus(
            SessionUpdateStatus::ReadyToReload {
                session_id,
                action: ClientMaintenanceAction::Update,
                version,
            },
        ));
        return Ok(());
    }

    crate::logging::info(&format!("Updated to {}. Restarting...", version));
    std::thread::sleep(std::time::Duration::from_millis(250));

    let exe = build::client_update_candidate(false)
        .map(|(p, _)| p)
        .or_else(|| std::env::current_exe().ok())
        .ok_or_else(|| anyhow::anyhow!("No executable path found after update"))?;
    let args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|arg| arg != "--serverless" && arg != "--no-serverless")
        .collect();

    let err = crate::platform::replace_process(reexec_command(&exe).args(&args).arg("--no-update"));

    Err(anyhow::anyhow!(
        "Failed to exec new binary {:?}: {}",
        exe,
        err
    ))
}

/// Explicit updates follow the configured channel for release and dev builds alike.
/// Source rebuilds belong to self-dev and /rebuild, not the stable update path.
pub fn run_update(channel: Option<&str>, set_channel_only: bool) -> Result<()> {
    let explicit_channel = channel
        .map(|value| {
            crate::config::UpdateChannel::parse(value)
                .ok_or_else(|| anyhow::anyhow!("Unknown update channel: {value}"))
        })
        .transpose()?;
    if let Some(channel) = explicit_channel {
        crate::config::Config::set_update_channel(channel)?;
        if set_channel_only {
            return Ok(());
        }
        super::output::print_centered(&format!("Update channel: {channel}"));
    } else if set_channel_only {
        anyhow::bail!("--set-channel-only requires --channel, --prerelease, or --stable");
    }
    let check_label =
        match explicit_channel.unwrap_or_else(|| crate::config::config().features.update_channel) {
            crate::config::UpdateChannel::Preview => "Checking GitHub for latest prerelease...",
            _ => "Checking GitHub for latest release...",
        };
    super::output::print_centered(check_label);
    match update::check_for_update_with_channel_blocking(explicit_channel) {
        Ok(Some(release)) => {
            super::output::print_centered(&format!(
                "Downloading {} \u{2192} {}...",
                jcode_build_meta::version(),
                release.tag_name
            ));
            let _path =
                update::download_and_install_blocking_with_progress(&release, |progress| {
                    super::output::print_centered(&format!(
                        "{} {}",
                        release.tag_name,
                        update::format_download_progress_bar(progress)
                    ));
                })?;
            super::output::print_centered(&format!("✅ Updated to {}", release.tag_name));
            if reload_server_after_update("installed update") {
                super::output::print_centered(
                    "Live-reloaded running jcode server and connected sessions.",
                );
            } else {
                super::output::print_centered("Next launch will use the new version.");
            }
        }
        Ok(None) => {
            if repair_stale_shared_server_after_update_check() {
                reload_server_after_update("repaired stale server target");
            }
            super::output::print_centered(&format!(
                "Already up to date ({})",
                jcode_build_meta::version()
            ));
        }
        Err(e) => {
            anyhow::bail!(
                "Update check failed: {}",
                update::summarize_update_error(&format!("{:#}", e))
            );
        }
    }
    Ok(())
}

fn repair_stale_shared_server_after_update_check() -> bool {
    match build::repair_stale_shared_server_channel() {
        Ok(build::SharedServerRepair::Repaired {
            previous,
            repaired_to,
        }) => {
            crate::logging::info(&format!(
                "update: repaired stale shared-server channel {:?} -> {}",
                previous, repaired_to
            ));
            super::output::print_centered(&format!(
                "Repaired stale server reload target: {}",
                repaired_to
            ));
            true
        }
        Ok(build::SharedServerRepair::AlreadyCurrent) => false,
        Err(error) => {
            crate::logging::warn(&format!(
                "update: failed to repair stale shared-server channel: {}",
                error
            ));
            false
        }
    }
}

fn reload_server_after_update(reason: &str) -> bool {
    let exe = build::client_update_candidate(false)
        .map(|(path, _)| path)
        .or_else(|| std::env::current_exe().ok());
    let Some(exe) = exe else {
        crate::logging::warn("update: could not find jcode binary to reload stale server");
        return false;
    };

    let output = ProcessCommand::new(&exe)
        .args(["--no-update", "server", "reload", "--force", "--json"])
        .output();
    match output {
        Ok(output) if output.status.success() => {
            let reloaded = serde_json::from_slice::<serde_json::Value>(&output.stdout)
                .ok()
                .and_then(|v| v.get("reloaded").and_then(|flag| flag.as_bool()))
                .unwrap_or(false);
            crate::logging::info(&format!(
                "update: requested server reload after {} via {:?} (reloaded={})",
                reason, exe, reloaded
            ));
            reloaded
        }
        Ok(output) => {
            crate::logging::warn(&format!(
                "update: server reload after {} failed with status {:?}: {}",
                reason,
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
            false
        }
        Err(error) => {
            crate::logging::warn(&format!(
                "update: failed to request server reload after {} via {:?}: {}",
                reason, exe, error
            ));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_restart_local_drops_serverless_route_and_grant() {
        let _lock = crate::storage::lock_test_env();
        let _socket = jcode_env::EnvVarGuard::set("JCODE_SOCKET", "/tmp/jcode-serverless-42.sock");
        let _owner = jcode_env::EnvVarGuard::set("JCODE_PER_RUN_SERVER_OWNER_PID", "42");
        let _runtime = jcode_env::EnvVarGuard::set("JCODE_SERVERLESS_RUNTIME", "serverless");
        let _grant = jcode_env::EnvVarGuard::set("JCODE_SERVERLESS_GRANT", "test-grant");
        let _dir = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", "local-runtime");
        let exe = std::env::current_exe().unwrap();
        let cmd = restart_command(&exe, "session_test", RestartMode::Local, false);
        assert_eq!(cmd.get_program(), exe.as_os_str());
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(&args[..3], ["--no-serverless", "--resume", "session_test"]);
        let marker = format!("{}:session_test", std::process::id());
        assert!(
            cmd.get_envs().any(|(key, value)| key == LOCAL_RESUME_ENV
                && value == Some(std::ffi::OsStr::new(&marker)))
        );
        assert!(
            !args
                .iter()
                .any(|arg| *arg == "--serverless" || *arg == "--socket")
        );
        for key in [
            "JCODE_SOCKET",
            "JCODE_PER_RUN_SERVER_OWNER_PID",
            "JCODE_SERVERLESS",
            "JCODE_SERVERLESS_HOST",
            "JCODE_SERVERLESS_GRANT",
        ]
        .into_iter()
        .chain(
            crate::serverless_client::SERVERLESS_SESSION_ENV
                .iter()
                .copied(),
        ) {
            assert!(
                cmd.get_envs().any(|(k, v)| k == key && v.is_none()),
                "{key}"
            );
        }
        assert!(
            cmd.get_envs().any(|(k, v)| k == "JCODE_RUNTIME_DIR"
                && v == Some(std::ffi::OsStr::new("local-runtime")))
        );
        assert_eq!(
            jcode_env::var("JCODE_SERVERLESS_GRANT").unwrap(),
            "test-grant"
        );
    }

    #[test]
    fn hot_restart_local_marker_is_session_scoped_and_consumed_before_spawn() {
        let _lock = crate::storage::lock_test_env();
        for (marker, local, expected) in [
            ("42:session_test", true, Some(42)),
            ("42:session_test", false, None),
            ("42:other", true, None),
            ("0:session_test", true, None),
            ("invalid:session_test", true, None),
            ("4294967296:session_test", true, None),
            ("session_test", true, None),
        ] {
            let _marker = jcode_env::EnvVarGuard::set(LOCAL_RESUME_ENV, marker);
            assert_eq!(take_local_resume(Some("session_test"), local), expected);
            assert!(jcode_env::var_os(LOCAL_RESUME_ENV).is_none());
            assert!(take_local_resume(Some("session_test"), true).is_none());
        }
    }

    #[test]
    fn pooled_restart_pins_the_same_socket_unless_switching_to_local() {
        let _lock = crate::storage::lock_test_env();
        let path = "/tmp/jcode-sl-0123456789abcdef0123456789abcdef.sock";
        let _runtime = jcode_env::EnvVarGuard::set("JCODE_SERVERLESS_RUNTIME", "serverless");
        let _pool = jcode_env::EnvVarGuard::set("JCODE_SERVERLESS_POOL_SOCKET", path);
        let _socket = jcode_env::EnvVarGuard::set("JCODE_SOCKET", path);
        for (mode, retained) in [(RestartMode::Preserve, true), (RestartMode::Local, false)] {
            let cmd = restart_command(std::path::Path::new("jcode"), "session_test", mode, false);
            let args: Vec<_> = cmd.get_args().map(|arg| arg.to_str().unwrap()).collect();
            assert_eq!(
                args.windows(2).any(|pair| pair == ["--socket", path]),
                retained
            );
            assert_eq!(args.contains(&"--serverless"), retained);
        }
    }

    #[test]
    fn hot_restart_preserves_serverless_socket_and_selfdev() {
        let _lock = crate::storage::lock_test_env();
        let _runtime = jcode_env::EnvVarGuard::set("JCODE_SERVERLESS_RUNTIME", "serverless");
        let _socket = jcode_env::EnvVarGuard::set("JCODE_SOCKET", "private.sock");
        let cmd = restart_command(
            std::path::Path::new("jcode"),
            "session_test",
            RestartMode::Preserve,
            true,
        );
        let args: Vec<_> = cmd.get_args().take(4).collect();
        assert_eq!(
            args,
            ["--serverless", "self-dev", "--resume", "session_test"]
        );
        assert!(
            cmd.get_envs().any(
                |(k, v)| k == "JCODE_SOCKET" && v == Some(std::ffi::OsStr::new("private.sock"))
            )
        );
    }

    fn assert_reexec_mode(runtime: Option<&str>, expected_arg: &str) {
        let _lock = crate::storage::lock_test_env();
        const RUNTIME: &str = "JCODE_SERVERLESS_RUNTIME";
        const RESUMING: &str = "JCODE_RESUMING";
        let previous_runtime = jcode_env::var_os(RUNTIME);
        let previous_resuming = jcode_env::var_os(RESUMING);
        match runtime {
            Some(value) => crate::env::set_var(RUNTIME, value),
            None => crate::env::remove_var(RUNTIME),
        }
        crate::env::set_var(RESUMING, "1");

        // Inspect the command, never replace the test process or spawn a client.
        let mut cmd = reexec_command(std::path::Path::new("jcode-test-binary"));
        cmd.args(["--resume", "test-session"]);
        let args: Vec<_> = cmd.get_args().map(|arg| arg.to_os_string()).collect();
        let env: Vec<_> = cmd
            .get_envs()
            .map(|(key, value)| (key.to_os_string(), value.map(|v| v.to_os_string())))
            .collect();

        for (key, previous) in [(RUNTIME, previous_runtime), (RESUMING, previous_resuming)] {
            match previous {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }

        assert_eq!(args, [expected_arg, "--resume", "test-session"]);
        assert!(env.contains(&(RUNTIME.into(), runtime.map(Into::into))));
        assert!(env.contains(&(RESUMING.into(), Some("1".into()))));
    }

    #[test]
    fn hot_exec_local_command_preserves_mode_and_overlay_removal() {
        assert_reexec_mode(None, "--no-serverless");
    }

    #[test]
    fn hot_exec_serverless_command_preserves_mode_and_overlay_value() {
        assert_reexec_mode(Some("gateway-runtime"), "--serverless");
    }

    #[test]
    fn hot_exec_blank_runtime_command_stays_local() {
        assert_reexec_mode(Some("  "), "--no-serverless");
    }

    #[test]
    fn update_fetch_slot_is_granted_when_the_stamp_cannot_be_written() {
        let _lock = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        // The home directory does not exist, so the stamp write fails.
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", temp.path().join("missing"));
        assert!(claim_update_fetch_slot());
    }

    #[test]
    fn update_fetch_slot_is_throttled_after_a_written_stamp() {
        let _lock = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", temp.path());
        assert!(claim_update_fetch_slot());
        assert!(!claim_update_fetch_slot());
    }
}
