//! Desktop-only development commands. Never invokes CLI selfdev or manipulates focus.
use super::{Tool, ToolContext, ToolOutput};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

pub struct DesktopSelfDevTool;

impl DesktopSelfDevTool {
    pub fn new() -> Self {
        Self
    }
}

#[derive(Debug, Deserialize)]
struct Input {
    action: String,
    #[serde(default)]
    instance: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    output: Option<String>,
    #[serde(default)]
    timeout_seconds: Option<u64>,
    /// Fixture flags forwarded to scripts/screenshot.py, e.g. ["--accounts"].
    #[serde(default)]
    screenshot_args: Option<Vec<String>>,
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    auto_crop: Option<bool>,
    #[serde(default)]
    attach_to_release: Option<bool>,
}

#[async_trait]
impl Tool for DesktopSelfDevTool {
    fn name(&self) -> &str {
        "desktop_selfdev"
    }

    fn description(&self) -> &str {
        "Build, reload, test, or screenshot Jcode Desktop from its checkout (not the CLI)."
    }

    fn parameters_schema(&self) -> Value {
        json!({"type":"object", "required":["action"], "properties": {
            "intent": super::intent_schema_property(),
            "action": {"type":"string", "enum":["status","build","reload","reload-bridge","test","screenshot","before-after","inspect"], "description":"reload rebuilds/reloads Desktop. reload-bridge restarts the harness API bridge onto this checkout's newest build. Never restart the bridge by hand from bash: this session talks through it. For UI changes: screenshot a baseline before editing, then before-after composes a side-by-side diff PNG."},
            "instance": {"type":"string", "enum":INSTANCES, "description":"Required if several Desktops run. single-panel hosts all --single-panel windows."},
            "command": {"type":"string", "description":"Test command, run in the Desktop checkout. Default cargo test."},
            "output": {"type":"string", "description":"Screenshot or before-after PNG path under target/. Default desktop-selfdev.png / desktop-before-after.png. Uses private Xvfb."},
            "screenshot_args": {"type":"array", "items":{"type":"string"}, "description":"scripts/screenshot.py fixture flags (--flag or --flag=value) for screenshot/before-after, e.g. [\"--accounts\"]. Use the same flags for baseline and after."},
            "before": {"type":"string", "description":"before-after: baseline PNG path under target/ from an earlier screenshot."},
            "after": {"type":"string", "description":"before-after: after PNG under target/. Omit to capture a fresh offline screenshot now."},
            "title": {"type":"string", "description":"before-after: header title, also the release attachment name."},
            "auto_crop": {"type":"boolean", "description":"before-after: crop tightly around changed pixels."},
            "attach_to_release": {"type":"boolean", "description":"before-after: save to changelog/discord/desktop-<title>.png so the next Desktop release announcement attaches it. Commit it after checking with read."},
            "timeout_seconds": {"type":"integer", "minimum":1, "maximum":600, "description":"Default 120. For longer jobs use bash."}
        }})
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        // No process-global cwd fallback: an absent context must not grant this mode.
        let root = desktop_root(ctx.working_dir.as_deref())?;
        let input: Input = serde_json::from_value(input)?;
        let timeout = input.timeout_seconds.unwrap_or(120);
        if !(1..=600).contains(&timeout) {
            bail!("timeout_seconds must be between 1 and 600");
        }
        if input.command.is_some() && input.action != "test" {
            bail!("command is supported only for test");
        }
        if input.output.is_some() && !matches!(input.action.as_str(), "screenshot" | "before-after")
        {
            bail!("output is supported only for screenshot and before-after");
        }
        if input.screenshot_args.is_some()
            && !matches!(input.action.as_str(), "screenshot" | "before-after")
        {
            bail!("screenshot_args is supported only for screenshot and before-after");
        }
        match input.action.as_str() {
            #[cfg(unix)]
            "reload-bridge" => {
                let launch = super::bridge_reload::desktop_bridge_launch(&root)?;
                return Ok(
                    super::bridge_reload::spawn_bridge_reload(&ctx.session_id, launch).await,
                );
            }
            "status" | "reload" | "build-reload" | "inspect" | "build" => (),
            "test" | "screenshot" => {
                let spec = command_spec(&root, &input, "debug", None)?;
                return run_command(&root, spec, timeout).await;
            }
            "before-after" | "before_after" => return before_after(&root, &input, timeout).await,
            other => bail!("Unknown desktop_selfdev action: {other}"),
        }
        let endpoint = select_instance(input.instance.as_deref())?;
        let mut host = match endpoint {
            Some(path) => Some(connect_host(&root, &path).await?),
            None => None,
        };
        if input.action == "status" {
            return Ok(ToolOutput::new(serde_json::to_string_pretty(&json!({
                "mode":"desktop", "repo":root,
                "instance": host.as_ref().map(|h| json!({"socket":h.path,"pid":h.pid,"profile":h.profile})),
                "default_build_profile":"debug", "reload_completion_verifiable":true,
                "note":"Instance metadata only. Host C protocol acknowledges reload completion (falls back to R on older hosts). Inspect lists UI preview states, not full app state."
            }))?));
        }
        // Desktop's C protocol rebuilds, reloads, and replies with completion status
        // (falling back to legacy R on older hosts). Keep build-reload callable for
        // older transcripts without advertising a duplicate action.
        if matches!(input.action.as_str(), "reload" | "build-reload") {
            let host = host.as_mut().context(
                "No Desktop instance is running. Start Desktop from this checkout first.",
            )?;
            let completed = host.reload(&root, timeout).await?;
            let message = if completed {
                "Host rebuilt and reloaded the Desktop UI cleanly."
            } else {
                "Host acknowledged legacy R (queued rebuild-and-reload). Restart the Desktop host once to enable completion acknowledgement."
            };
            return Ok(ToolOutput::new(serde_json::to_string_pretty(&json!({
                "action":input.action,"socket":host.path,"pid":host.pid,
                "acknowledged":true,"completed":completed,
                "message":message
            }))?));
        }
        let profile = host.as_ref().map(|h| h.profile.as_str()).unwrap_or("debug");
        let pid = host.as_ref().map(|h| h.pid);
        let spec = command_spec(&root, &input, profile, pid)?;
        // Release the read-only probe connection before running a potentially long job.
        drop(host);
        run_command(&root, spec, timeout).await
    }
}

fn desktop_root(cwd: Option<&Path>) -> Result<PathBuf> {
    cwd.and_then(jcode_selfdev_types::desktop_repo_root)
        .context("desktop_selfdev is available only inside a Jcode Desktop source checkout (ctx.working_dir). It is distinct from CLI selfdev.")
}

#[derive(Debug, PartialEq, Eq)]
struct CommandSpec {
    program: String,
    args: Vec<String>,
    note: String,
}

fn command_spec(
    root: &Path,
    input: &Input,
    profile: &str,
    pid: Option<u32>,
) -> Result<CommandSpec> {
    let (program, args, note) = match input.action.as_str() {
        "build" => {
            let mut args = vec!["build", "-p", "jcode-desktop", "-p", "jcode-desktop-ui"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>();
            if profile == "release" {
                args.push("--release".into());
            } else if profile != "debug" {
                args.extend(["--profile".into(), profile.into()]);
            }
            (
                "cargo",
                args,
                format!("Paired Desktop host/UI build, profile {profile}. Does not reload."),
            )
        }
        "test" => match &input.command {
            Some(command) if !command.trim().is_empty() => (
                "bash",
                vec!["-c".into(), command.clone()],
                "Provided test command, Desktop repository cwd.".into(),
            ),
            Some(_) => bail!("test command must not be empty"),
            None => (
                "cargo",
                vec!["test".into()],
                "Desktop repository tests.".into(),
            ),
        },
        "screenshot" => {
            let output = Path::new(input.output.as_deref().unwrap_or("desktop-selfdev.png"));
            if output.as_os_str().is_empty()
                || output
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
            {
                bail!("Screenshot output must be a relative path under target without . or ..");
            }
            let output = target_path(root, output)?;
            let mut args = vec!["scripts/screenshot.py".into(), output.display().to_string()];
            args.extend(screenshot_flags(input)?);
            ("python3", args, "Build current debug Desktop and capture a private Xvfb/offline fixture. Independent of the live host, not a capture of its window.".into())
        }
        "inspect" => {
            let pid = pid.context("No verified Desktop instance for inspection. Start Desktop with --hot-reload first.")?;
            ("python3", vec!["scripts/preview-state.py".into(), "--list".into(), "--pid".into(), pid.to_string()],
                "Read-only UI preview catalog. Requires the host's self-development preview endpoint. Not full live application state.".into())
        }
        _ => bail!("Action does not route to a subprocess"),
    };
    Ok(CommandSpec {
        program: program.into(),
        args,
        note,
    })
}

/// Resolve a relative path under the Desktop checkout's target/, refusing escapes and symlinks.
fn target_path(root: &Path, relative: &Path) -> Result<PathBuf> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        bail!(
            "Path must be relative under target without . or ..: {}",
            relative.display()
        );
    }
    let path = root.join("target").join(relative);
    // Refuse existing symlink components, including target, before anything writes.
    reject_symlink_components(&path)?;
    Ok(path)
}

fn screenshot_flags(input: &Input) -> Result<Vec<String>> {
    for flag in input.screenshot_args.iter().flatten() {
        let name = flag.split_once('=').map_or(flag.as_str(), |(name, _)| name);
        if !name.starts_with("--")
            || name.len() < 3
            || !name[2..]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
            || name == "--binary"
        {
            bail!(
                "Invalid screenshot flag {flag:?}. Use scripts/screenshot.py fixture flags like --accounts."
            );
        }
    }
    Ok(input.screenshot_args.iter().flatten().cloned().collect())
}

fn release_slug(title: &str) -> String {
    let slug: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug: String = slug.chars().take(60).collect();
    if slug.is_empty() {
        "ui-change".into()
    } else {
        slug
    }
}

/// Desktop analogue of CLI `selfdev before-after`: compose a baseline and a
/// fresh offline screenshot into one side-by-side diff PNG.
async fn before_after(root: &Path, input: &Input, timeout: u64) -> Result<ToolOutput> {
    let before = input
        .before
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .context(
            "`before` is required: capture a baseline first with action=screenshot before editing",
        )?;
    let before = target_path(root, Path::new(before.trim()))?;
    if !before.is_file() {
        bail!("`before` file not found: {}", before.display());
    }
    let mut capture = None;
    let after = match input.after.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(after) => target_path(root, Path::new(after.trim()))?,
        None => {
            let after = target_path(root, Path::new("desktop-selfdev-after.png"))?;
            let mut args = vec!["scripts/screenshot.py".into(), after.display().to_string()];
            args.extend(screenshot_flags(input)?);
            let spec = CommandSpec {
                program: "python3".into(),
                args,
                note: "Capture the after state on a private Xvfb with offline fixtures.".into(),
            };
            let (ok, report) = run_command_status(root, spec, timeout).await?;
            if !ok {
                return Ok(ToolOutput::new(report));
            }
            capture = Some(report);
            after
        }
    };
    if !after.is_file() {
        bail!("`after` file not found: {}", after.display());
    }
    let attach = input.attach_to_release.unwrap_or(false);
    let output = if attach {
        if input.output.is_some() {
            bail!("output and attach_to_release are mutually exclusive");
        }
        let dir = root.join("changelog").join("discord");
        reject_symlink_components(&dir)?;
        std::fs::create_dir_all(&dir)?;
        let slug = release_slug(input.title.as_deref().unwrap_or("ui-change"));
        dir.join(format!("desktop-{slug}.png"))
    } else {
        target_path(
            root,
            Path::new(
                input
                    .output
                    .as_deref()
                    .unwrap_or("desktop-before-after.png"),
            ),
        )?
    };
    let mut args = vec![
        "scripts/compose_before_after.py".into(),
        "--before".into(),
        before.display().to_string(),
        "--after".into(),
        after.display().to_string(),
        "--output".into(),
        output.display().to_string(),
    ];
    if let Some(title) = input.title.as_deref().filter(|s| !s.trim().is_empty()) {
        args.extend(["--title".into(), title.trim().into()]);
    }
    if input.auto_crop == Some(true) {
        args.push("--auto-crop".into());
    }
    let spec = CommandSpec {
        program: "python3".into(),
        args,
        note: "Compose a side-by-side before/after diff PNG.".into(),
    };
    let (ok, report) = run_command_status(root, spec, timeout).await?;
    if !ok {
        return Ok(ToolOutput::new(report));
    }
    let release_note = if attach {
        " Saved under changelog/discord/: commit and push it after checking, and the next Desktop release announcement attaches it."
    } else {
        ""
    };
    Ok(ToolOutput::new(serde_json::to_string_pretty(&json!({
        "png": output,
        "before": before,
        "after": after,
        "after_capture": capture,
        "compose": report,
        "next": format!("Call read on {} and verify the diff renders cleanly and shows no private data.{release_note}", output.display()),
    }))?))
}

fn reject_symlink_components(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                bail!("Refusing symlink path: {}", current.display())
            }
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Desktop hosts reachable through a fixed per-user socket name.
const INSTANCES: &[&str] = &["main", "no-sidebar", "single-panel"];

fn instance_socket_name(name: &str) -> &'static str {
    match name {
        "no-sidebar" => "jcode-desktop-no-sidebar.sock",
        "single-panel" => "jcode-desktop-single-panel.sock",
        _ => "jcode-desktop.sock",
    }
}

fn select_instance(name: Option<&str>) -> Result<Option<PathBuf>> {
    let names: Vec<&'static str> = match name {
        None => INSTANCES.to_vec(),
        Some(name) => match INSTANCES.iter().find(|known| **known == name) {
            Some(known) => vec![*known],
            None => bail!("instance must be one of: {}", INSTANCES.join(", ")),
        },
    };
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    let mut paths = Vec::new();
    for name in names {
        let filename = instance_socket_name(name);
        let path = if let Some(runtime) = &runtime {
            PathBuf::from(runtime).join(filename)
        } else {
            let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
            if user.is_empty() || user.contains('/') || user.contains('\\') {
                bail!("Unsafe USER value for Desktop instance discovery");
            }
            std::env::temp_dir().join(format!("{user}-{filename}"))
        };
        // macOS commonly aliases /tmp and /var. Resolve the directory, never the socket.
        let parent = path.parent().context("Desktop socket has no parent")?;
        let parent = match parent.canonicalize() {
            Ok(parent) => parent,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let path = parent.join(path.file_name().context("Desktop socket has no filename")?);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => paths.push((name, path)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    choose_instance(paths)
}

fn choose_instance(mut paths: Vec<(&str, PathBuf)>) -> Result<Option<PathBuf>> {
    if paths.len() > 1 {
        let found = paths.iter().map(|(name, _)| *name).collect::<Vec<_>>();
        bail!(
            "Multiple Desktop instances exist ({}). Specify instance. No reload was sent.",
            found.join(", ")
        );
    }
    Ok(paths.pop().map(|(_, path)| path))
}

struct Host {
    path: PathBuf,
    pid: u32,
    profile: String,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    stream: tokio::net::UnixStream,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn connect_host(root: &Path, path: &Path) -> Result<Host> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    reject_symlink_components(path)?;
    let meta = std::fs::symlink_metadata(path)?;
    let uid = unsafe { libc::geteuid() };
    if !meta.file_type().is_socket() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        bail!(
            "Refusing unsafe Desktop instance socket: {}",
            path.display()
        );
    }
    let stream = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::UnixStream::connect(path),
    )
    .await??;
    let peer = stream.peer_cred()?;
    if peer.uid() != uid {
        bail!("Desktop socket peer belongs to another user");
    }
    let (pid, exe) = peer_process(&stream)?;
    let profile = host_profile(root, &exe)?;
    Ok(Host {
        path: path.into(),
        pid,
        profile,
        stream,
    })
}

#[cfg(target_os = "linux")]
fn peer_process(stream: &tokio::net::UnixStream) -> Result<(u32, PathBuf)> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let pid = stream
        .peer_cred()?
        .pid()
        .filter(|pid| *pid > 0)
        .context("Desktop socket has no peer PID")? as u32;
    let exe = std::fs::read_link(format!("/proc/{pid}/exe"))?;
    // Cargo atomically replaces the host executable during a paired UI build.
    // The authenticated running host still belongs to that checkout afterward.
    let bytes = exe.as_os_str().as_bytes();
    let bytes = bytes.strip_suffix(b" (deleted)").unwrap_or(bytes);
    Ok((
        pid,
        PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())),
    ))
}

#[cfg(target_os = "macos")]
fn peer_process(stream: &tokio::net::UnixStream) -> Result<(u32, PathBuf)> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStringExt;
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of_val(&pid) as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut len,
        )
    };
    if result != 0 || pid <= 0 {
        bail!(
            "Cannot authenticate Desktop peer PID: {}",
            std::io::Error::last_os_error()
        );
    }
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let size = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if size <= 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    buffer.truncate(buffer.iter().position(|b| *b == 0).unwrap_or(size as usize));
    Ok((
        pid as u32,
        PathBuf::from(std::ffi::OsString::from_vec(buffer)),
    ))
}

fn host_profile(root: &Path, exe: &Path) -> Result<String> {
    // Reject installed binaries, other checkouts and ambiguous custom target directories.
    let relative = exe
        .strip_prefix(root.join("target"))
        .context("Desktop instance is not a build from this checkout's target directory")?;
    let parts = relative.components().collect::<Vec<_>>();
    if parts.len() != 2 || parts[1].as_os_str() != "jcode-desktop" {
        bail!(
            "Cannot safely determine the Desktop instance build profile: {}",
            exe.display()
        );
    }
    let profile = parts[0]
        .as_os_str()
        .to_str()
        .context("Non-UTF8 build profile")?;
    if profile.is_empty()
        || !profile
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("Invalid Desktop build profile");
    }
    Ok(profile.into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
async fn connect_host(_root: &Path, _path: &Path) -> Result<Host> {
    bail!(
        "Safe Desktop instance verification currently requires Linux or macOS peer process credentials"
    )
}

impl Host {
    /// Request a rebuild-and-reload and wait for completion via the `C` protocol.
    /// Returns `Ok(true)` when the host confirmed completion, `Ok(false)` when
    /// falling back to legacy fire-and-forget `R` on an older host, or `Err` if
    /// the rebuild/reload failed or timed out.
    async fn reload(&mut self, root: &Path, timeout_secs: u64) -> Result<bool> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            let line = tokio::time::timeout(Duration::from_secs(timeout_secs), async {
                self.stream.write_all(b"C").await?;
                let mut reader = BufReader::new(&mut self.stream);
                let mut line = String::new();
                reader.read_line(&mut line).await?;
                Ok::<_, anyhow::Error>(line)
            })
            .await
            .context("Desktop reload completion timed out.")??;

            if line.is_empty() {
                // Older host closed the connection without replying to unknown 'C'.
                // Fall back to legacy 'R' on a fresh verified connection.
                let mut legacy = connect_host(root, &self.path).await?;
                tokio::time::timeout(Duration::from_secs(3), async {
                    legacy.stream.write_all(b"R").await?;
                    let mut response = [0; 3];
                    legacy.stream.read_exact(&mut response).await?;
                    if &response != b"ok\n" {
                        bail!("Invalid Desktop reload acknowledgement");
                    }
                    Ok::<_, anyhow::Error>(())
                })
                .await
                .context("Desktop reload acknowledgement timed out. Request may have been queued, do not blindly retry.")??;
                return Ok(false);
            }

            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed == "ok" {
                return Ok(true);
            }
            if let Some(err) = trimmed.strip_prefix("err:") {
                bail!("Desktop reload failed: {err}");
            }
            bail!("Invalid Desktop reload completion response: {trimmed}");
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            bail!(
                "Desktop reload for {} with timeout {timeout_secs}s requires Linux or macOS instance verification",
                root.display()
            );
        }
    }
}

const OUTPUT_LIMIT: usize = 64 * 1024;

async fn bounded_output(mut reader: impl AsyncRead + Unpin) -> Result<String> {
    let mut kept = Vec::new();
    let mut buf = [0; 8192];
    let mut truncated = false;
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let take = n.min(OUTPUT_LIMIT - kept.len());
        kept.extend_from_slice(&buf[..take]);
        truncated |= take < n;
    }
    let mut text = String::from_utf8_lossy(&kept).into_owned();
    if truncated {
        text.push_str("\n[output truncated after 64 KiB]");
    }
    Ok(text)
}

// Kill the entire private process group on timeout or cancellation, including Xvfb/compiler descendants.
struct ProcessGroup(u32);
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.0 as i32), libc::SIGKILL);
        }
    }
}

async fn run_command(root: &Path, spec: CommandSpec, timeout: u64) -> Result<ToolOutput> {
    Ok(ToolOutput::new(
        run_command_status(root, spec, timeout).await?.1,
    ))
}

async fn run_command_status(
    root: &Path,
    spec: CommandSpec,
    timeout: u64,
) -> Result<(bool, String)> {
    let mut command = tokio::process::Command::new(&spec.program);
    command
        .args(&spec.args)
        // The Desktop checkout's .cargo/config.toml supplies its own
        // metadata-neutral rustc wrapper. An inherited workspace wrapper (for
        // example from Jcode's dev_cargo.sh) would be hashed into Desktop's
        // workspace crate metadata and split the hot-reload plugin ABI from
        // the running host, so never pass one through.
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.as_std_mut().process_group(0);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("Start {} in {}", spec.program, root.display()))?;
    let _group = ProcessGroup(child.id().context("Missing child PID")?);
    let stdout = child.stdout.take().context("Missing stdout")?;
    let stderr = child.stderr.take().context("Missing stderr")?;
    let result = tokio::time::timeout(Duration::from_secs(timeout), async {
        tokio::try_join!(
            async { child.wait().await.map_err(anyhow::Error::from) },
            bounded_output(stdout),
            bounded_output(stderr)
        )
    })
    .await;
    let (status, stdout, stderr) = match result {
        Ok(result) => result?,
        Err(_) => bail!(
            "Desktop command timed out after {timeout}s. Its private process group was terminated. Use bash/background from {} for longer jobs.",
            root.display()
        ),
    };
    Ok((
        status.success(),
        serde_json::to_string_pretty(&json!({
            "program":spec.program,"args":spec.args,"cwd":root,"note":spec.note,
            "success":status.success(),"exit_code":status.code(),"stdout":stdout,"stderr":stderr
        }))?,
    ))
}

#[cfg(test)]
#[path = "desktop_selfdev_tests.rs"]
mod tests;
