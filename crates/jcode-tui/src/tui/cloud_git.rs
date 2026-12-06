//! Independent, read-only git snapshots for a local TUI attached over SSH.
//! No render-time process or network I/O. Each source owns one bounded worker
//! and retries after failures. SSH does not require a matching remote Jcode.
use super::info_widget::{DirtyFile, GitInfo};
#[cfg(not(test))]
use std::path::PathBuf;
#[cfg(not(test))]
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::AsyncReadExt;
#[path = "cloud_git_stderr.rs"]
mod stderr_timing;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum RepoState {
    #[default]
    Loading,
    Unavailable,
    NoRepository,
    Ready(GitInfo),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DualGitInfo {
    pub local_is_source: bool,
    pub local: RepoState,
    pub cloud: RepoState,
}

// Fixed script and NUL-framed status avoid shell interpolation and ambiguous
// filenames. A failed status query must never turn into a clean snapshot.
const SCRIPT: &str = r#"
export GIT_OPTIONAL_LOCKS=0 LC_ALL=C
command -v git >/dev/null 2>&1 || exit 43
[ -d "$1" ] || exit 43
cd -- "$1" || exit 43
root=$(git rev-parse --show-toplevel 2>&1) || {
    case "$root" in *'not a git repository'*) exit 42 ;; *) exit 43 ;; esac
}
branch=$(git symbolic-ref --quiet --short HEAD 2>/dev/null || git rev-parse --short HEAD 2>/dev/null) || exit 43
counts=$(git rev-list --left-right --count 'HEAD...@{upstream}' 2>/dev/null) || counts='0 0'
printf 'jcode-git-v1\000%s\000%s\000%s\000' "$root" "$branch" "$counts"
git status --porcelain=v1 -z --untracked-files=all || exit 43
printf '\000'
git diff --numstat HEAD 2>/dev/null || :
"#;

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn command(
    host: Option<&str>,
    config: Option<&std::path::Path>,
    dir: &str,
) -> tokio::process::Command {
    script_command(host, config, dir, SCRIPT)
}

pub(crate) fn script_command(
    host: Option<&str>,
    config: Option<&std::path::Path>,
    dir: &str,
    script: &str,
) -> tokio::process::Command {
    script_command_inner(host, config, dir, script, false)
}

/// Large JSON transcripts benefit from SSH's negotiated stream compression.
/// Small workspace probes keep their existing uncompressed transport.
pub(crate) fn compressed_script_command(
    host: Option<&str>,
    config: Option<&std::path::Path>,
    dir: &str,
    script: &str,
) -> tokio::process::Command {
    script_command_inner(host, config, dir, script, true)
}

fn script_command_inner(
    host: Option<&str>,
    config: Option<&std::path::Path>,
    dir: &str,
    script: &str,
    compressed: bool,
) -> tokio::process::Command {
    let mut cmd = if let Some(host) = host {
        let mut cmd = jcode_env::tokio_command("ssh");
        let managed_config = host == "jcode-cloud"
            && config.is_some_and(|path| {
                crate::storage::jcode_dir().is_ok_and(|home| path == home.join("cloud/ssh_config"))
            });
        if compressed {
            cmd.arg("-C");
        }
        if let Some(config) = config {
            cmd.arg("-F").arg(config);
        }
        cmd.args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "Tunnel=no",
            "-o",
            "AddKeysToAgent=no",
            "-o",
            "UpdateHostKeys=no",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "PermitLocalCommand=no",
            "-o",
            "RemoteCommand=none",
            "-o",
            "SessionType=default",
            "-o",
            "ControlMaster=no",
            "-o",
            "ConnectTimeout=8",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=1",
        ]);
        // Borrow the account-scoped managed master without owning or stopping
        // it. Custom SSH configurations remain isolated from arbitrary muxes.
        if !managed_config {
            cmd.args(["-S", "none"]);
        }
        cmd.arg("--")
            .arg(host)
            .arg(format!("sh -c {} sh {}", quote(script), quote(dir)));
        cmd
    } else {
        let mut cmd = jcode_env::tokio_command("sh");
        cmd.args(["-c", script, "sh", dir]);
        cmd
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    cmd
}

async fn probe(command: tokio::process::Command) -> RepoState {
    probe_with_timeout(command, Duration::from_secs(12)).await
}

/// Read a specific workspace without consulting the active TUI attachment.
/// Used by selected-session previews on their background loader thread.
pub(crate) async fn probe_workspace(
    host: Option<&str>,
    config: Option<&std::path::Path>,
    dir: &str,
) -> RepoState {
    if dir.is_empty() || host.is_some_and(|host| host.is_empty() || host.starts_with('-')) {
        return RepoState::Unavailable;
    }
    probe(command(host, config, dir)).await
}

async fn probe_with_timeout(command: tokio::process::Command, deadline: Duration) -> RepoState {
    match bounded_output_for(command, deadline, 1024 * 1024, WorkspaceOperation::GitProbe).await {
        Some((status, _)) if status.code() == Some(42) => RepoState::NoRepository,
        Some((status, bytes)) if status.success() => parse(&bytes)
            .map(RepoState::Ready)
            .unwrap_or(RepoState::Unavailable),
        _ => RepoState::Unavailable,
    }
}

/// Fixed vocabulary only: never include paths, commands, hosts, or session content.
#[derive(Clone, Copy)]
pub(crate) enum WorkspaceOperation {
    GitProbe,
    InventoryPrepare,
    InventoryProjection,
    Preview,
    CloudStatus,
    CloudStatusDirectories,
}

impl WorkspaceOperation {
    fn label(self) -> &'static str {
        match self {
            Self::GitProbe => "git_probe",
            Self::InventoryPrepare => "inventory_prepare",
            Self::InventoryProjection => "inventory_projection",
            Self::Preview => "preview",
            Self::CloudStatus => "cloud_status",
            Self::CloudStatusDirectories => "cloud_status_directories",
        }
    }
}

#[cfg(test)]
pub(crate) async fn bounded_output(
    command: tokio::process::Command,
    deadline: Duration,
    limit: usize,
) -> Option<(std::process::ExitStatus, Vec<u8>)> {
    bounded_output_for(command, deadline, limit, WorkspaceOperation::GitProbe).await
}

pub(crate) async fn bounded_output_for(
    mut command: tokio::process::Command,
    deadline: Duration,
    limit: usize,
    operation: WorkspaceOperation,
) -> Option<(std::process::ExitStatus, Vec<u8>)> {
    let mut timing = super::cloud_latency::Span::new("workspace_command");
    timing.operation(operation.label());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.as_std_mut().process_group(0);
        #[cfg(target_os = "linux")]
        {
            let parent = std::process::id();
            // Kill SSH and git even when the UI exits without running Drop.
            // SAFETY: the hook only calls async-signal-safe jcode_sys wrappers.
            unsafe {
                command.as_std_mut().pre_exec(move || {
                    jcode_sys::set_parent_death_signal(libc::SIGKILL)?;
                    if jcode_sys::getppid() as u32 != parent {
                        jcode_sys::raise(libc::SIGKILL);
<<<<<<< HEAD
                        return Err(std::io::Error::from_raw_os_error(libc::ECHILD));
||||||| parent of 481c6d420 (fix unit-value lint in linux kill hook)
                        let _ = jcode_sys::raise(libc::SIGKILL);
=======
>>>>>>> 481c6d420 (fix unit-value lint in linux kill hook)
                    }
                    Ok(())
                });
            }
        }
    }
    command
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let Ok(mut child) = command.spawn() else {
        return None;
    };
    let _process_group = stderr_timing::ProcessGroup(child.id());
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let result = tokio::time::timeout(deadline, async {
        let output = async {
            let mut bytes = Vec::new();
            stdout
                .take(limit.saturating_add(1) as u64)
                .read_to_end(&mut bytes)
                .await
                .ok()?;
            if bytes.len() > limit {
                return None;
            }
            let status = child.wait().await.ok()?;
            Some((status, bytes))
        };
        let diagnostics = async {
            stderr_timing::drain(stderr, |record| crate::logging::info(&record)).await;
            Ok::<(), ()>(())
        };
        // No detached reader can outlive cancellation or this deadline. An
        // oversized stdout cancels the stderr drain immediately.
        match tokio::try_join!(async { output.await.ok_or(()) }, diagnostics) {
            Ok((output, ())) => Some(output),
            Err(()) => None,
        }
    })
    .await;
    match result {
        Ok(Some(output)) => {
            timing.finish(if output.0.success() { "ok" } else { "error" });
            Some(output)
        }
        result => {
            timing.finish(if result.is_err() { "timeout" } else { "error" });
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                // Own process group only, including ProxyCommand descendants.
                if let Err(error) = jcode_sys::kill(-(pid as i32), libc::SIGKILL)
                    && error.raw_os_error() != Some(libc::ESRCH)
                {
                    crate::logging::warn(&format!(
                        "Failed to stop cloud git process group: {error}"
                    ));
                }
            }
            if let Err(error) = child.kill().await {
                crate::logging::debug(&format!("Failed to stop cloud git child: {error}"));
            }
            if let Err(error) = child.wait().await {
                crate::logging::debug(&format!("Failed to reap cloud git child: {error}"));
            }
            None
        }
    }
}

fn parse(bytes: &[u8]) -> Option<GitInfo> {
    let mut fields = bytes.splitn(5, |b| *b == 0);
    if fields.next()? != b"jcode-git-v1" {
        return None;
    }
    let root = String::from_utf8_lossy(fields.next()?).into_owned();
    let branch = String::from_utf8_lossy(fields.next()?).into_owned();
    let counts = String::from_utf8_lossy(fields.next()?);
    let mut counts = counts.split_whitespace();
    let mut info = GitInfo {
        repo_root: Some(root.into()),
        branch,
        ahead: counts.next()?.parse().ok()?,
        behind: counts.next()?.parse().ok()?,
        ..Default::default()
    };
    let mut records = fields.next()?.split(|b| *b == 0);
    loop {
        let record = records.next()?;
        if record.is_empty() {
            break;
        }
        if record.len() < 4 || record[2] != b' ' {
            return None;
        }
        let x = record[0];
        let y = record[1];
        if x == b'?' {
            info.untracked += 1;
        } else {
            if x != b' ' {
                info.staged += 1;
            }
            if y != b' ' {
                info.modified += 1;
            }
        }
        let path = String::from_utf8_lossy(&record[3..]).into_owned();
        if x == b'R' || x == b'C' || y == b'R' || y == b'C' {
            records.next()?;
        }
        info.dirty_total += 1;
        if info.dirty_files.len() < 10 {
            info.dirty_files.push(DirtyFile::new(
                super::app::helpers::porcelain_status_letter(x, y),
                path,
            ));
        }
    }
    let numstat = records.collect::<Vec<_>>().join(&0);
    let text = String::from_utf8_lossy(&numstat);
    let stats = super::app::helpers::parse_numstat(&text);
    for (added, removed) in stats.values() {
        info.added_total += added.unwrap_or(0);
        info.removed_total += removed.unwrap_or(0);
    }
    for file in &mut info.dirty_files {
        if let Some(&(added, removed)) = stats.get(&file.path) {
            file.added = added;
            file.removed = removed;
        }
    }
    Some(info)
}

static CLIENT_FOCUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

fn probe_wake() -> &'static tokio::sync::Notify {
    static WAKE: std::sync::OnceLock<tokio::sync::Notify> = std::sync::OnceLock::new();
    WAKE.get_or_init(tokio::sync::Notify::new)
}

/// Each probe spawns a shell and git (plus ssh for the cloud side). A
/// backgrounded window shows nothing, so it only needs a slow safety refresh;
/// regaining focus or a repo-mutating tool wakes the workers immediately.
fn probe_period() -> Duration {
    // Seed once from the state carried across a client re-exec, so a window
    // that was already in the background keeps the slow period.
    static SEED: std::sync::Once = std::sync::Once::new();
    SEED.call_once(|| {
        if !crate::tui::focus_carryover::initial_focus() {
            CLIENT_FOCUSED.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    });
    if CLIENT_FOCUSED.load(std::sync::atomic::Ordering::Relaxed) {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(120)
    }
}

pub(crate) fn note_client_focus(focused: bool) {
    let was = CLIENT_FOCUSED.swap(focused, std::sync::atomic::Ordering::Relaxed);
    if focused && !was {
        refresh_soon();
    }
}

/// Re-probe both repos now instead of at the next period.
pub(crate) fn refresh_soon() {
    probe_wake().notify_waiters();
}

/// Sleep until the next SSH probe is due: the focus-dependent period, or an
/// earlier wake from focus regain or a repo-mutating tool.
pub(crate) async fn wait_for_next_probe() {
    let _ = tokio::time::timeout(probe_period(), probe_wake().notified()).await;
}

/// Starts exactly two independent workers for this attach. No shared cache
/// with the ordinary local status-line probe, and no stale success on failure.
#[cfg(not(test))]
pub(crate) fn gather() -> Option<DualGitInfo> {
    let host = super::ssh_remote_host()?;
    if host.starts_with('-') || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    static CACHE: OnceLock<Arc<Mutex<DualGitInfo>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| {
        let cache = Arc::new(Mutex::new(DualGitInfo {
            local_is_source: jcode_env::var("JCODE_SSH_LOCAL_IS_SOURCE").as_deref() == Ok("1"),
            ..Default::default()
        }));
        let local = jcode_env::var("JCODE_SSH_LOCAL_WORKING_DIR").ok();
        let remote = jcode_env::var("JCODE_SSH_WORKING_DIR").ok();
        let config = jcode_env::var_os("JCODE_SSH_CONFIG").map(PathBuf::from);
        for (is_cloud, dir) in [(false, local), (true, remote)] {
            let cache = cache.clone();
            let host = host.clone();
            let config = config.clone();
            std::thread::spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                runtime.block_on(async move {
                    loop {
                        let state = if let Some(dir) = &dir {
                            probe(command(
                                is_cloud.then_some(host.as_str()),
                                config.as_deref(),
                                dir,
                            ))
                            .await
                        } else {
                            RepoState::Unavailable
                        };
                        let changed = {
                            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                            let slot = if is_cloud {
                                &mut guard.cloud
                            } else {
                                &mut guard.local
                            };
                            let changed = *slot != state;
                            *slot = state;
                            changed
                        };
                        if changed {
                            crate::bus::Bus::global()
                                .publish(crate::bus::BusEvent::GitInfoRefreshed);
                        }
                        wait_for_next_probe().await;
                    }
                });
            });
        }
        cache
    });
    Some(cache.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

#[cfg(test)]
pub(crate) fn gather() -> Option<DualGitInfo> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_handles_rename_newline_and_independent_counts() {
        let info = parse(b"jcode-git-v1\0/repo\0main\x002 3\0R  new name\0old name\0?? a\nb\0 M tracked\0\x001\t2\ttracked\n").unwrap();
        assert_eq!(
            (info.staged, info.modified, info.untracked, info.dirty_total),
            (1, 1, 1, 3)
        );
        assert_eq!(info.dirty_files[1].path, "a\nb");
        assert_eq!(
            (
                info.ahead,
                info.behind,
                info.added_total,
                info.removed_total
            ),
            (2, 3, 1, 2)
        );
        assert!(parse(b"bad response").is_none());
        assert!(parse(b"jcode-git-v1\0/repo\0main\x000 0\0 M truncated").is_none());
    }
    #[tokio::test]
    async fn live_independent_repositories_and_missing_path() {
        let local = tempfile::tempdir().unwrap();
        let cloud = tempfile::tempdir().unwrap();
        for dir in [local.path(), cloud.path()] {
            assert!(
                jcode_env::command("git")
                    .args(["init", "-q"])
                    .arg(dir)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        std::fs::write(local.path().join("local-only"), "local\n").unwrap();
        std::fs::write(cloud.path().join("cloud-only"), "remote\n").unwrap();
        let RepoState::Ready(local_info) =
            probe(command(None, None, local.path().to_str().unwrap())).await
        else {
            panic!("local probe")
        };
        let RepoState::Ready(cloud_info) =
            probe(command(None, None, cloud.path().to_str().unwrap())).await
        else {
            panic!("cloud probe")
        };
        assert_eq!(local_info.dirty_files[0].path, "local-only");
        assert_eq!(cloud_info.dirty_files[0].path, "cloud-only");
        std::fs::remove_file(cloud.path().join("cloud-only")).unwrap();
        let RepoState::Ready(clean) =
            probe(command(None, None, cloud.path().to_str().unwrap())).await
        else {
            panic!("clean probe")
        };
        assert_eq!(clean.dirty_total, 0);
        assert_eq!(
            probe(command(None, None, "/nonexistent/jcode-git-probe")).await,
            RepoState::Unavailable
        );
        let no_repo = tempfile::tempdir().unwrap();
        assert_eq!(
            probe(command(None, None, no_repo.path().to_str().unwrap())).await,
            RepoState::NoRepository
        );
    }
    #[tokio::test]
    async fn failed_or_oversized_probes_never_look_clean_and_timeout_is_bounded() {
        let mut failed = jcode_env::tokio_command("sh");
        failed
            .args([
                "-c",
                "printf 'jcode-git-v1\\000/repo\\000main\\0000 0\\000\\000'; exit 1",
            ])
            .stdout(std::process::Stdio::piped());
        assert_eq!(probe(failed).await, RepoState::Unavailable);
        let mut oversized = jcode_env::tokio_command("sh");
        oversized
            .args(["-c", "head -c 1048577 /dev/zero"])
            .stdout(std::process::Stdio::piped());
        assert_eq!(probe(oversized).await, RepoState::Unavailable);
        let mut stalled = jcode_env::tokio_command("sh");
        stalled
            .args(["-c", "sleep 30"])
            .stdout(std::process::Stdio::piped());
        let start = std::time::Instant::now();
        assert_eq!(
            probe_with_timeout(stalled, Duration::from_millis(40)).await,
            RepoState::Unavailable
        );
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn transcript_compression_does_not_change_workspace_probe_transport() {
        let config = std::path::Path::new("/private/config");
        let args = |cmd: tokio::process::Command| {
            cmd.as_std()
                .get_args()
                .map(|s| s.to_string_lossy().to_string())
                .collect::<Vec<_>>()
        };
        let compressed = args(compressed_script_command(
            Some("cloud-host"),
            Some(config),
            "session",
            "printf test",
        ));
        let ordinary = args(script_command(
            Some("cloud-host"),
            Some(config),
            "session",
            "printf test",
        ));
        assert_eq!(compressed[0], "-C");
        assert_eq!(&compressed[1..], ordinary.as_slice());
        assert!(
            compressed
                .iter()
                .any(|arg| arg == "StrictHostKeyChecking=yes")
        );
    }

    #[test]
    fn managed_cloud_reads_borrow_mux_but_custom_transports_remain_isolated() {
        let _lock = crate::storage::lock_test_env();
        let home = crate::storage::jcode_dir().unwrap();
        let managed = home.join("cloud/ssh_config");
        for (host, config, borrow) in [
            ("jcode-cloud", managed.as_path(), true),
            ("custom-host", managed.as_path(), false),
            (
                "jcode-cloud",
                std::path::Path::new("/private/config"),
                false,
            ),
        ] {
            let cmd = compressed_script_command(Some(host), Some(config), "session", "true");
            let args: Vec<_> = cmd
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy())
                .collect();
            assert_eq!(args.iter().any(|a| a == "-S"), !borrow);
            assert!(args.iter().any(|a| a == "ControlMaster=no"));
            assert!(!args.iter().any(|a| a == "ControlMaster=auto"));
            assert!(args.iter().any(|a| a == "ClearAllForwardings=yes"));
        }
    }

    #[test]
    fn ssh_command_quotes_workspace_and_reuses_private_config() {
        let cmd = command(
            Some("cloud-host"),
            Some(std::path::Path::new("/private/config")),
            "/repo/a'b",
        );
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();
        assert_eq!(&args[..2], ["-F", "/private/config"]);
        assert!(args.last().unwrap().ends_with("'/repo/a'\\''b'"));
        assert!(args.iter().any(|s| s == "BatchMode=yes"));
        assert!(args.iter().any(|s| s == "ForwardX11=no"));
        assert!(args.iter().any(|s| s == "Tunnel=no"));
        assert!(args.iter().any(|s| s == "AddKeysToAgent=no"));
        assert!(args.iter().any(|s| s == "UpdateHostKeys=no"));
    }
}
