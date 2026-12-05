use super::*;

pub(super) fn native_host_manifest_json(kind: BrowserKind, host_path: &str) -> serde_json::Value {
    let mut manifest = serde_json::json!({
        "name": NATIVE_HOST_NAME,
        "description": "Native host for Browser Agent Bridge (managed by jcode)",
        "path": host_path,
        "type": "stdio",
    });
    if kind.family() == BrowserFamily::Gecko {
        manifest["allowed_extensions"] =
            serde_json::json!([EXTENSION_ID_LOCAL, EXTENSION_ID_LISTED]);
    } else {
        manifest["allowed_origins"] =
            serde_json::json!([format!("chrome-extension://{}/", CHROMIUM_EXTENSION_ID)]);
    }
    manifest
}

/// Whether an existing manifest already points at a live host and allows the
/// extension this browser uses.
pub(super) fn native_host_manifest_is_valid_for_path(
    kind: BrowserKind,
    existing: &serde_json::Value,
    expected_path: &std::path::Path,
) -> bool {
    let host_ok = existing["path"].as_str().is_some_and(|p| {
        let path = std::path::Path::new(p);
        path.is_absolute() && path == expected_path && host_is_executable(path)
    });
    let allowed_ok = if kind.family() == BrowserFamily::Gecko {
        existing["allowed_extensions"]
            .as_array()
            .is_some_and(|ids| {
                ids.len() == 2
                    && ids
                        .iter()
                        .any(|id| id.as_str() == Some(EXTENSION_ID_LISTED))
                    && ids.iter().any(|id| id.as_str() == Some(EXTENSION_ID_LOCAL))
            })
    } else {
        let origin = format!("chrome-extension://{}/", CHROMIUM_EXTENSION_ID);
        existing["allowed_origins"]
            .as_array()
            .is_some_and(|origins| {
                origins.len() == 1 && origins[0].as_str() == Some(origin.as_str())
            })
    };
    existing["name"].as_str() == Some(NATIVE_HOST_NAME)
        && existing["type"].as_str() == Some("stdio")
        && host_ok
        && allowed_ok
}

pub(super) fn host_is_executable(path: &std::path::Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(super) fn install_native_host_manifest_for(kind: BrowserKind) -> Result<bool> {
    let dirs = native_messaging_hosts_dirs_for(kind)?;
    let host_path = std::path::absolute(host_binary_path())?;
    write_native_host_manifests(kind, dirs, &host_path)
}

pub(super) fn write_native_host_manifests(
    kind: BrowserKind,
    dirs: Vec<PathBuf>,
    host_path: &std::path::Path,
) -> Result<bool> {
    if !host_path.is_absolute() || !host_is_executable(host_path) {
        return Err(anyhow::anyhow!(
            "Host binary not found at {}. The native messaging host is required for the {} extension to communicate with the bridge.",
            host_path.display(),
            kind.display_name()
        ));
    }
    let manifest = native_host_manifest_json(kind, &host_path.to_string_lossy());
    let mut wrote_any = false;
    for manifest_dir in dirs {
        let manifest_path = manifest_dir.join(format!("{}.json", NATIVE_HOST_NAME));
        let valid = match std::fs::read_to_string(&manifest_path) {
            Ok(contents) => match serde_json::from_str::<serde_json::Value>(&contents) {
                Ok(existing) => native_host_manifest_is_valid_for_path(kind, &existing, host_path),
                Err(error) => {
                    crate::logging::warn(&format!(
                        "Replacing invalid native host manifest {}: {error}",
                        manifest_path.display()
                    ));
                    false
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => {
                crate::logging::warn(&format!(
                    "Cannot read native host manifest {}: {error}",
                    manifest_path.display()
                ));
                false
            }
        };
        if !valid {
            std::fs::create_dir_all(&manifest_dir)?;
            use std::io::Write;
            let mut file = tempfile::NamedTempFile::new_in(&manifest_dir)?;
            file.write_all(serde_json::to_string_pretty(&manifest)?.as_bytes())?;
            file.persist(&manifest_path)?;
            wrote_any = true;
        }
        #[cfg(target_os = "windows")]
        register_windows_native_host_manifest(kind, &manifest_path)?;
    }
    Ok(wrote_any)
}

#[cfg(target_os = "windows")]
pub(super) fn register_windows_native_host_manifest(
    kind: BrowserKind,
    manifest_path: &std::path::Path,
) -> Result<()> {
    for root in kind.windows_native_host_registry_roots() {
        let key = format!(r"{}\{}", root, NATIVE_HOST_NAME);
        let output = std::process::Command::new("reg")
            .args([
                "add",
                &key,
                "/ve",
                "/t",
                "REG_SZ",
                "/d",
                &manifest_path.to_string_lossy(),
                "/f",
            ])
            .output()
            .context("Failed to register the native messaging host in the Windows registry")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let details = if stderr.trim().is_empty() {
                stdout.trim().to_string()
            } else {
                stderr.trim().to_string()
            };
            anyhow::bail!(
                "Failed to register the {} native messaging host in the Windows registry: {}",
                kind.display_name(),
                details
            );
        }
    }
    Ok(())
}

pub(super) fn native_messaging_hosts_dirs_for(kind: BrowserKind) -> Result<Vec<PathBuf>> {
    let mut dirs = kind.native_messaging_dirs();
    if kind.family() == BrowserFamily::Chromium {
        dirs.extend(extra_native_messaging_dirs(
            std::env::var_os("JCODE_BROWSER_NATIVE_HOST_DIRS").as_deref(),
        ));
    }
    if dirs.is_empty() {
        anyhow::bail!(
            "{} does not use native messaging on this platform",
            kind.display_name()
        );
    }
    Ok(dirs)
}

/// Extra `NativeMessagingHosts` directories for Chromium forks jcode does not
/// know (Helium, Vivaldi, Thorium, ...), from `JCODE_BROWSER_NATIVE_HOST_DIRS`
/// (an OS path list). Setup installs the Chromium host manifest there too.
pub(super) fn extra_native_messaging_dirs(value: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    let Some(value) = value else {
        return Vec::new();
    };
    std::env::split_paths(value)
        .filter(|p| !p.as_os_str().is_empty())
        .collect()
}

pub async fn apply_bridge_browser_env_async<C: BridgeEnv>(command: &mut C, browser: Option<&str>) {
    let endpoint = match browser.and_then(BrowserKind::parse) {
        Some(kind) => discover_native_endpoint(kind).await,
        None => None,
    };
    apply_bridge_browser_env_with_endpoint(command, browser, endpoint.as_ref());
}

#[cfg(target_os = "macos")]
pub(super) async fn discover_native_endpoint(kind: BrowserKind) -> Option<NativeHostEndpoint> {
    match tokio::task::spawn_blocking(move || attested_native_host_endpoint(kind)).await {
        Ok(endpoint) => endpoint,
        Err(error) => {
            browser_diagnostic(format!(
                "endpoint_worker_failed cancelled={}",
                error.is_cancelled()
            ));
            None
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub(super) async fn discover_native_endpoint(_kind: BrowserKind) -> Option<NativeHostEndpoint> {
    None
}

#[cfg(target_os = "macos")]
async fn reattest_native_endpoint(
    kind: BrowserKind,
    endpoint: &NativeHostEndpoint,
) -> Option<NativeHostEndpoint> {
    let endpoint = endpoint.clone();
    match tokio::task::spawn_blocking(move || reattest_captured_endpoint(kind, &endpoint)).await {
        Ok(endpoint) => endpoint,
        Err(error) => {
            browser_diagnostic(format!(
                "reattest_worker_failed cancelled={}",
                error.is_cancelled()
            ));
            None
        }
    }
}
#[cfg(not(target_os = "macos"))]
async fn reattest_native_endpoint(
    kind: BrowserKind,
    endpoint: &NativeHostEndpoint,
) -> Option<NativeHostEndpoint> {
    reattest_captured_endpoint(kind, endpoint)
}

pub(super) fn apply_bridge_browser_env_with_endpoint<C: BridgeEnv>(
    command: &mut C,
    browser: Option<&str>,
    _endpoint: Option<&NativeHostEndpoint>,
) {
    #[cfg(target_os = "macos")]
    {
        // Browser-launched native hosts inherit macOS's per-user temp directory,
        // not Jcode's scratch TMPDIR. The bridge registry uses temp_dir() unless
        // an existing XDG_RUNTIME_DIR is supplied. Keep that explicit override,
        // but align the child's TMPDIR without changing the agent environment.
        command.set_env("TMPDIR", &macos_native_host_temp_dir().to_string_lossy());
    }
    if let Some(browser) = browser.filter(|b| !b.is_empty() && *b != "auto") {
        command.set_env("FAB_BROWSER", browser);
        #[cfg(target_os = "macos")]
        if BrowserKind::parse(browser).is_some() {
            // FAB_WS_URL has precedence over the bridge's permissive host
            // selector. Missing attestation must never choose another browser.
            let port = _endpoint.map(|_endpoint| _endpoint.entry.port).unwrap_or(0);
            command.set_env("FAB_WS_URL", &format!("ws://127.0.0.1:{port}"));
        }
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub(super) struct RegisteredBridgeHost {
    pub(super) port: u16,
    pub(super) pid: u32,
    #[serde(default)]
    pub(super) browser: Option<String>,
    #[serde(default)]
    pub(super) process: Option<String>,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NativeHostEndpoint {
    pub(super) entry: RegisteredBridgeHost,
    pub(super) host_executable: PathBuf,
    pub(super) parent_executable: PathBuf,
    pub(super) parent_pid: u32,
    pub(super) host_started: (u64, u64),
}

#[cfg(not(any(target_os = "macos", test)))]
pub(super) type NativeHostEndpoint = ();

#[cfg(any(target_os = "macos", test))]
pub(super) fn macos_process_is_exact_browser(path: &std::path::Path, kind: BrowserKind) -> bool {
    #[cfg(target_os = "macos")]
    let clone_root = macos_native_host_temp_dir()
        .parent()
        .map(|parent| parent.join("X"))
        .and_then(|root| {
            let Ok(root) = std::fs::canonicalize(root) else {
                return None;
            };
            Some(root)
        });
    #[cfg(not(target_os = "macos"))]
    let clone_root: Option<PathBuf> = None;
    macos_process_is_exact_browser_with_clone_root(path, kind, clone_root.as_deref())
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn normalize_macos_var_path(path: &std::path::Path) -> PathBuf {
    // macOS /var is an alias of /private/var. No other prefix or filesystem
    // alias is generalized by this matcher.
    match path.strip_prefix("/var") {
        Ok(relative) => std::path::Path::new("/private/var").join(relative),
        Err(_) => path.to_path_buf(),
    }
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn macos_process_is_exact_browser_with_clone_root(
    path: &std::path::Path,
    kind: BrowserKind,
    clone_root: Option<&std::path::Path>,
) -> bool {
    let executable = match kind {
        BrowserKind::Firefox => "firefox",
        BrowserKind::Chrome => "Google Chrome",
        BrowserKind::Chromium => "Chromium",
        BrowserKind::Edge => "Microsoft Edge",
        BrowserKind::Brave => "Brave Browser",
        BrowserKind::Opera => "Opera",
        BrowserKind::Safari => return false,
    };
    if !path.is_absolute()
        || path
            .to_str()
            .is_none_or(|path| path.split('/').any(|part| part == "." || part == ".."))
    {
        return false;
    }
    // Installed app executables and OS code-sign clones are separate exact
    // routes. A clone may never be recognized by a broad app-name substring.
    let path = normalize_macos_var_path(path);
    let root = clone_root
        .filter(|root| root.is_absolute())
        .map(normalize_macos_var_path);
    let relative = root.as_ref().and_then(|root| {
        let Ok(relative) = path.strip_prefix(root) else {
            return None;
        };
        Some(relative)
    });
    let Some(relative) = relative else {
        return path.ends_with(format!(
            "{}.app/Contents/MacOS/{executable}",
            kind.macos_app_name()
        ));
    };
    let components: Vec<_> = relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(component) => component.to_str(),
            _ => None,
        })
        .collect();
    if components.len() != 6 {
        return false;
    }
    let namespace = format!("{}.code_sign_clone", kind.macos_bundle_id());
    let app = format!("{}.app.bundle", kind.macos_app_name());
    components[0] == namespace
        && components[1]
            .strip_prefix("code_sign_clone.")
            .is_some_and(|nonce| {
                !nonce.is_empty()
                    && nonce
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric())
            })
        && components[2] == app
        && components[3] == "Contents"
        && components[4] == "MacOS"
        && components[5] == executable
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn native_host_entry_matches_process_evidence(
    entry: &RegisteredBridgeHost,
    kind: BrowserKind,
    host_executable: &std::path::Path,
    expected_host: &std::path::Path,
    parent_executable: &std::path::Path,
    same_user: bool,
) -> bool {
    (8766..8776).contains(&entry.port)
        && entry.port != BRIDGE_RELAY_PORT
        && entry.pid > 0
        && entry.pid <= i32::MAX as u32
        && same_user
        && host_executable.is_absolute()
        && host_executable == expected_host
        && macos_process_is_exact_browser(parent_executable, kind)
        && entry
            .process
            .as_deref()
            .is_some_and(|process| std::path::Path::new(process) == parent_executable)
        && entry.browser.as_deref().is_none_or(|browser| {
            BrowserKind::parse(browser) == Some(kind)
                || (kind == BrowserKind::Chromium
                    && BrowserKind::parse(browser) == Some(BrowserKind::Chrome))
        })
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn lsof_loopback_listeners(output: &str) -> Vec<RegisteredBridgeHost> {
    let mut pid = None;
    let mut listeners = Vec::new();
    for line in output.lines() {
        if let Some(value) = line.strip_prefix('p') {
            pid = match value.parse::<u32>() {
                Ok(pid) if pid > 0 && pid <= i32::MAX as u32 => Some(pid),
                _ => None,
            };
            continue;
        }
        let (Some(pid), Some(address)) = (pid, line.strip_prefix('n')) else {
            continue;
        };
        let Some(port) = address.strip_prefix("127.0.0.1:") else {
            continue;
        };
        let Ok(port) = port.parse::<u16>() else {
            continue;
        };
        if (8766..8776).contains(&port) && port != BRIDGE_RELAY_PORT {
            listeners.push(RegisteredBridgeHost {
                port,
                pid,
                browser: None,
                process: None,
            });
        }
    }
    listeners.sort_by_key(|entry| (entry.port, entry.pid));
    listeners.dedup_by_key(|entry| (entry.port, entry.pid));
    listeners
}

#[cfg(test)]
pub(super) fn lsof_proves_loopback_listener(output: &str, pid: u32, port: u16) -> bool {
    lsof_loopback_listeners(output)
        .iter()
        .any(|entry| entry.pid == pid && entry.port == port)
}

#[cfg(target_os = "macos")]
pub(super) fn bounded_lsof_output(args: &[&str]) -> Option<String> {
    let started = std::time::Instant::now();
    let output = bounded_process_output(
        std::path::Path::new("/usr/sbin/lsof"),
        args,
        LISTENER_DISCOVERY_TIMEOUT,
    );
    if output.is_none() {
        browser_diagnostic(format!(
            "listener_discovery_failed elapsed_ms={}",
            started.elapsed().as_millis()
        ));
    }
    output
}

// A real macOS lsof scan exceeded the previous 500ms budget (2.523s including
// termination), falsely marking an unchanged live host silent. Keep one bounded
// attempt, but allow normal kernel enumeration to finish under host load.
#[cfg(any(target_os = "macos", test))]
pub(super) const LISTENER_DISCOVERY_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(5);

#[cfg(any(target_os = "macos", test))]
pub(super) fn captured_listener_entry(
    output: &str,
    pid: u32,
    port: u16,
) -> Option<RegisteredBridgeHost> {
    lsof_loopback_listeners(output)
        .into_iter()
        .find(|entry| entry.pid == pid && entry.port == port)
}

#[cfg(target_os = "macos")]
pub(super) fn reattest_captured_endpoint(
    kind: BrowserKind,
    expected: &NativeHostEndpoint,
) -> Option<NativeHostEndpoint> {
    let pid = expected.entry.pid.to_string();
    let port = format!("-iTCP:{}", expected.entry.port);
    let output = bounded_lsof_output(&["-nP", "-a", "-p", &pid, &port, "-sTCP:LISTEN", "-Fpn"])?;
    let entry = captured_listener_entry(&output, expected.entry.pid, expected.entry.port)?;
    let actual = attest_listener_entry(kind, entry)?;
    (actual == *expected).then_some(actual)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn reattest_captured_endpoint(
    _kind: BrowserKind,
    _expected: &NativeHostEndpoint,
) -> Option<NativeHostEndpoint> {
    None
}

pub(super) fn browser_diagnostic(message: String) {
    crate::logging::warn(&message);
    if std::env::var("JCODE_BROWSER_DIAGNOSTICS").as_deref() == Ok("1") {
        eprintln!("[browser diagnostic] {message}");
    }
}

pub(super) fn safe_probe_output_summary(output: &std::process::Output) -> String {
    format!(
        "status={} stdout_bytes={} stderr_bytes={}",
        output.status,
        output.stdout.len(),
        output.stderr.len()
    )
}

pub(super) fn endpoint_probe_identity(
    _endpoint: Option<&NativeHostEndpoint>,
) -> Option<(u32, u16, u32, u64, u64)> {
    #[cfg(any(target_os = "macos", test))]
    return _endpoint.map(|_endpoint| {
        (
            _endpoint.entry.pid,
            _endpoint.entry.port,
            _endpoint.parent_pid,
            _endpoint.host_started.0,
            _endpoint.host_started.1,
        )
    });
    #[cfg(not(any(target_os = "macos", test)))]
    {
        None
    }
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn bounded_process_output(
    program: &std::path::Path,
    args: &[&str],
    timeout: std::time::Duration,
) -> Option<String> {
    let Ok(mut child) = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return None;
    };
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    browser_diagnostic(format!(
                        "listener_command_exit pid={} status={status}",
                        child.id()
                    ));
                    return None;
                }
                let Ok(output) = child.wait_with_output() else {
                    return None;
                };
                if output.stdout.len() > 65_536 {
                    return None;
                }
                let Ok(output) = String::from_utf8(output.stdout) else {
                    return None;
                };
                return Some(output);
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5))
            }
            _ => {
                browser_diagnostic(format!(
                    "listener_command_deadline pid={} timeout_ms={}",
                    child.id(),
                    timeout.as_millis()
                ));
                if let Err(error) = child.kill() {
                    browser_diagnostic(format!("listener_command_kill_failed: {error}"));
                }
                if let Err(error) = child.wait() {
                    browser_diagnostic(format!("listener_command_reap_failed: {error}"));
                }
                return None;
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) fn macos_process_path(pid: u32) -> Option<PathBuf> {
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    let mut buffer = [0_u8; 4096];
    // SAFETY: proc_pidpath writes at most the supplied writable buffer size.
    let length =
        unsafe { libc::proc_pidpath(pid as i32, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if length <= 0 {
        return None;
    }
    let nul = buffer.iter().position(|byte| *byte == 0)?;
    let Ok(path) = std::str::from_utf8(&buffer[..nul]) else {
        return None;
    };
    Some(PathBuf::from(path))
}

#[cfg(target_os = "macos")]
pub(super) fn macos_process_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    // SAFETY: proc_pidinfo receives a writable buffer of the exact struct size.
    let written = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size as i32,
        )
    };
    if written != size as i32 {
        return None;
    }
    // SAFETY: the full struct was initialized successfully by proc_pidinfo.
    Some(unsafe { info.assume_init() })
}

#[cfg(target_os = "macos")]
pub(super) fn attested_native_host_endpoint(kind: BrowserKind) -> Option<NativeHostEndpoint> {
    // v0.10.1 can overwrite another host's registry entry with the default port
    // after binding a different port. Kernel listener ownership is authoritative,
    // so missing or corrupt registry files cannot hide a correctly running host.
    let output = bounded_lsof_output(&["-nP", "-iTCP:8766-8775", "-sTCP:LISTEN", "-Fpn"])?;
    let entries = lsof_loopback_listeners(&output);
    let listener_count = entries.len();
    let mut rejected = 0;
    for entry in entries {
        let Some(endpoint) = attest_listener_entry(kind, entry) else {
            rejected += 1;
            continue;
        };
        return Some(endpoint);
    }
    browser_diagnostic(format!(
        "endpoint_attestation_rejected browser={kind:?} listeners={listener_count} rejected={rejected}"
    ));
    None
}

#[cfg(target_os = "macos")]
pub(super) fn attest_listener_entry(
    kind: BrowserKind,
    mut entry: RegisteredBridgeHost,
) -> Option<NativeHostEndpoint> {
    let Ok(expected_host) = std::fs::canonicalize(host_binary_path()) else {
        return None;
    };
    let info = macos_process_info(entry.pid)?;
    let Ok(host) = std::fs::canonicalize(macos_process_path(entry.pid)?) else {
        return None;
    };
    let parent = macos_process_path(info.pbi_ppid)?;
    entry.process = Some(parent.to_string_lossy().into_owned());
    let same_user = info.pbi_uid == unsafe { libc::getuid() };
    if !native_host_entry_matches_process_evidence(
        &entry,
        kind,
        &host,
        &expected_host,
        &parent,
        same_user,
    ) {
        return None;
    }
    Some(NativeHostEndpoint {
        entry,
        host_executable: host,
        parent_executable: parent,
        parent_pid: info.pbi_ppid,
        host_started: (info.pbi_start_tvsec, info.pbi_start_tvusec),
    })
}

#[cfg(not(target_os = "macos"))]
pub(super) fn attested_native_host_endpoint(_kind: BrowserKind) -> Option<NativeHostEndpoint> {
    None
}

/// Exact native-host process evidence, not a requested-browser inference.
#[cfg(target_os = "macos")]
pub fn native_host_identity_evidence(kind: BrowserKind) -> Option<serde_json::Value> {
    let endpoint = attested_native_host_endpoint(kind)?;
    Some(
        serde_json::json!({"source":"native_host_process","port":endpoint.entry.port,"host_pid":endpoint.entry.pid,"parent_pid":endpoint.parent_pid,"host_executable":endpoint.host_executable,"parent_executable":endpoint.parent_executable}),
    )
}

#[cfg(not(target_os = "macos"))]
pub fn native_host_identity_evidence(_kind: BrowserKind) -> Option<serde_json::Value> {
    None
}

#[cfg(target_os = "macos")]
pub(super) fn macos_native_host_temp_dir() -> &'static std::path::Path {
    static DIRECTORY: std::sync::LazyLock<PathBuf> = std::sync::LazyLock::new(|| {
        let mut buffer = [0_u8; 4096];
        // SAFETY: the buffer is writable for exactly the size supplied. confstr
        // reports the required size including its terminating NUL. No environment
        // mutation or subprocess is needed, and allocation/probing are bounded.
        let length = unsafe {
            libc::confstr(
                libc::_CS_DARWIN_USER_TEMP_DIR,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        parse_macos_temp_directory(&buffer, length).unwrap_or_else(|| PathBuf::from("/tmp"))
    });
    &DIRECTORY
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn parse_macos_temp_directory(buffer: &[u8], length: usize) -> Option<PathBuf> {
    if length <= 1 || length > buffer.len() {
        return None;
    }
    let Ok(value) = std::ffi::CStr::from_bytes_with_nul(&buffer[..length]) else {
        return None;
    };
    let Ok(value) = value.to_str() else {
        return None;
    };
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

/// How long to wait for the browser CLI before declaring the bridge dead.
///
/// The CLI round-trips to the Firefox extension over `ws://127.0.0.1:8766`. If
/// the extension is missing, disabled, or Firefox is closed, nothing ever
/// answers and an unbounded `.output().await` hangs `browser status` and
/// `browser setup` for minutes. See #602.
pub(super) const BRIDGE_PING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Run the browser CLI with a hard timeout, killing the child if it overruns.
///
/// `Ok(None)` means the call timed out, which callers treat as "not
/// responding" so they fail fast instead of hanging.
pub(super) async fn run_browser_cli_capped(
    bin: &std::path::Path,
    args: &[&str],
    timeout: std::time::Duration,
    kind: Option<BrowserKind>,
) -> Result<Option<std::process::Output>> {
    let endpoint = match kind {
        Some(kind) => discover_native_endpoint(kind).await,
        None => None,
    };
    run_browser_cli_capped_with_endpoint(bin, args, timeout, kind, endpoint.as_ref()).await
}

pub(super) async fn run_browser_cli_capped_with_endpoint(
    bin: &std::path::Path,
    args: &[&str],
    timeout: std::time::Duration,
    kind: Option<BrowserKind>,
    endpoint: Option<&NativeHostEndpoint>,
) -> Result<Option<std::process::Output>> {
    let mut cmd = tokio::process::Command::new(bin);
    // Status and capability probes address the selected host directly, never
    // a daemon inherited from another agent or browser.
    cmd.args(args)
        .kill_on_drop(true)
        .env_remove("BROWSER_SESSION");
    apply_bridge_browser_env_with_endpoint(&mut cmd, kind.map(bridge_browser_name), endpoint);

    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(output) => Ok(Some(output?)),
        Err(_) => {
            crate::logging::warn(&format!(
                "browser CLI '{}' timed out after {}s; treating the bridge as not responding",
                args.first().copied().unwrap_or("(no action)"),
                timeout.as_secs()
            ));
            Ok(None)
        }
    }
}

pub(super) async fn check_browser_ping(kind: BrowserKind) -> Result<bool> {
    Ok(bridge_ping_info(kind)
        .await?
        .as_ref()
        .is_some_and(|info| ping_matches(info, kind)))
}

/// Ping the bridge and return the extension's reply (which names the browser
/// and transport on bridge v0.10+), or `None` if nothing answered.
pub(super) async fn bridge_ping_info(kind: BrowserKind) -> Result<Option<serde_json::Value>> {
    let endpoint = discover_native_endpoint(kind).await;
    bridge_ping_info_at_endpoint(kind, endpoint.as_ref()).await
}

/// Normalize ambiguous extension reports only against the unchanged native owner.
/// Chromium shares Chrome's UA token; legacy Firefox omits its browser field.
#[cfg(any(target_os = "macos", test))]
pub(super) fn accept_attested_browser_ping(
    info: &mut serde_json::Value,
    kind: BrowserKind,
    before: Option<&NativeHostEndpoint>,
    after: Option<&NativeHostEndpoint>,
) -> bool {
    let Some(endpoint) = before else {
        return false;
    };
    let ambiguous = match kind {
        BrowserKind::Firefox => info.get("browser").is_none(),
        BrowserKind::Chromium => info["browser"].as_str() == Some("chrome"),
        _ => false,
    };
    if !ambiguous
        || info["pong"].as_bool() != Some(true)
        || after != Some(endpoint)
        || !macos_process_is_exact_browser(&endpoint.parent_executable, kind)
    {
        return false;
    }
    info["browser"] = serde_json::json!(kind.id());
    info["identity_evidence"] = serde_json::json!("native_host_process");
    info["attested_port"] = serde_json::json!(endpoint.entry.port);
    info["attested_host_pid"] = serde_json::json!(endpoint.entry.pid);
    true
}

pub(super) async fn bridge_ping_info_at_endpoint(
    kind: BrowserKind,
    endpoint: Option<&NativeHostEndpoint>,
) -> Result<Option<serde_json::Value>> {
    let bin = browser_binary_path();
    if !bin.exists() {
        return Ok(None);
    }

    match run_browser_cli_capped_with_endpoint(
        &bin,
        &["ping"],
        BRIDGE_PING_TIMEOUT,
        Some(kind),
        endpoint,
    )
    .await?
    {
        Some(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let Ok(info) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else {
                crate::logging::warn(&format!(
                    "browser ping invalid JSON: requested={kind:?} endpoint={:?} stdout_bytes={}",
                    endpoint_probe_identity(endpoint),
                    output.stdout.len()
                ));
                return Ok(None);
            };
            if info["pong"].as_bool() != Some(true) {
                crate::logging::warn(&format!(
                    "browser ping omitted true pong: requested={kind:?} endpoint={:?} stdout_bytes={}",
                    endpoint_probe_identity(endpoint),
                    output.stdout.len()
                ));
                return Ok(None);
            }
            let after = match endpoint {
                Some(endpoint) => reattest_native_endpoint(kind, endpoint).await,
                None => None,
            };
            if endpoint.is_some() && after.as_ref() != endpoint {
                browser_diagnostic(format!(
                    "browser ping endpoint changed: requested={kind:?} before={:?} after={:?}",
                    endpoint_probe_identity(endpoint),
                    endpoint_probe_identity(after.as_ref())
                ));
                return Ok(None);
            }
            #[cfg(target_os = "macos")]
            let mut info = info;
            #[cfg(target_os = "macos")]
            accept_attested_browser_ping(&mut info, kind, endpoint, after.as_ref());
            Ok(Some(info))
        }
        Some(output) => {
            crate::logging::warn(&format!(
                "browser ping failed: requested={kind:?} endpoint={:?} {}",
                endpoint_probe_identity(endpoint),
                safe_probe_output_summary(&output)
            ));
            Ok(None)
        }
        None => Ok(None),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BridgeActionSupport {
    Supported,
    Unsupported,
    Unavailable,
}

pub(super) fn bridge_capabilities_from_probes(
    probes: &[(&str, BridgeActionSupport)],
) -> Option<Vec<String>> {
    if probes
        .iter()
        .any(|(_, support)| *support == BridgeActionSupport::Unavailable)
    {
        return None;
    }
    Some(
        probes
            .iter()
            .filter(|(_, support)| *support == BridgeActionSupport::Unsupported)
            .map(|(action, _)| (*action).to_string())
            .collect(),
    )
}

pub(super) async fn probe_bridge_action_support(
    action: &str,
    params_json: &str,
    kind: BrowserKind,
    endpoint: Option<&NativeHostEndpoint>,
) -> Result<BridgeActionSupport> {
    let bin = browser_binary_path();
    if !bin.exists() {
        return Ok(BridgeActionSupport::Unavailable);
    }

    if let Some(captured) = endpoint {
        let after = reattest_native_endpoint(kind, captured).await;
        if after.as_ref() != endpoint {
            browser_diagnostic(format!(
                "capability_endpoint_changed action={action} browser={kind:?} before={:?} after={:?}",
                endpoint_probe_identity(endpoint),
                endpoint_probe_identity(after.as_ref())
            ));
            return Ok(BridgeActionSupport::Unavailable);
        }
    }
    let Some(output) = run_browser_cli_capped_with_endpoint(
        &bin,
        &[action, params_json],
        BRIDGE_PING_TIMEOUT,
        Some(kind),
        endpoint,
    )
    .await?
    else {
        // A dead bridge cannot tell us whether the action exists. Report
        // transport unavailability, not an unsupported extension action.
        return Ok(BridgeActionSupport::Unavailable);
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = if stderr.trim().is_empty() {
        stdout.trim().to_string()
    } else if stdout.trim().is_empty() {
        stderr.trim().to_string()
    } else {
        format!("{}\n{}", stderr.trim(), stdout.trim())
    };

    let unsupported = combined.contains(&format!("Unknown action: {}", action));
    if unsupported {
        browser_diagnostic(format!(
            "capability_unknown_action action={action} browser={kind:?} {}",
            safe_probe_output_summary(&output)
        ));
    }
    Ok(if unsupported {
        BridgeActionSupport::Unsupported
    } else {
        BridgeActionSupport::Supported
    })
}

/// Oldest extension release that implements every required action.
pub(super) const MIN_PROBE_FREE_EXTENSION: (u64, u64, u64) = (0, 10, 0);

/// Whether the ping came from an extension new enough to support every
/// required action. Extensions report `extensionVersion` since 0.10, so for
/// them the per-action probes are skipped. Those probes ran inside the user's
/// focused tab before every browser action and could each wait out the 10s
/// bridge timeout on a page whose content script was still loading.
pub(super) fn ping_reports_current_extension(info: &serde_json::Value) -> bool {
    info.get("extensionVersion")
        .and_then(|v| v.as_str())
        .and_then(browser_update::parse_version)
        .is_some_and(|v| v >= MIN_PROBE_FREE_EXTENSION)
}

pub(super) async fn probe_bridge_missing_actions(
    kind: BrowserKind,
    endpoint: Option<&NativeHostEndpoint>,
) -> Result<Option<Vec<String>>> {
    let mut probes = Vec::new();
    for (action, params_json) in REQUIRED_BRIDGE_ACTION_PROBES {
        let support = probe_bridge_action_support(action, params_json, kind, endpoint).await?;
        if support == BridgeActionSupport::Unavailable {
            return Ok(None);
        }
        probes.push((*action, support));
    }
    Ok(bridge_capabilities_from_probes(&probes))
}
