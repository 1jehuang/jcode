#![deny(unsafe_code)]
use anyhow::Result;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(windows)]
use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use std::sync::{LazyLock, Mutex};
#[cfg(windows)]
use std::time::{Duration, Instant};

#[cfg(windows)]
const SECRET_HARDEN_CACHE_TTL: Duration = Duration::from_secs(60);
#[cfg(windows)]
const SECRET_HARDEN_FAILURE_BACKOFF: Duration = Duration::from_secs(5);
#[cfg(windows)]
const SECRET_HARDEN_DEFER_DELAY: Duration = Duration::from_secs(30);

#[cfg(windows)]
#[derive(Clone, Copy)]
enum SecretHardenAttempt {
    InFlight,
    Succeeded(Instant),
    Failed(Instant),
}

#[cfg(windows)]
#[derive(Default)]
struct SecretHardenState {
    directories: HashMap<PathBuf, SecretHardenAttempt>,
    files: HashMap<PathBuf, SecretHardenAttempt>,
    pending_directories: HashSet<PathBuf>,
    pending_files: HashSet<PathBuf>,
    worker_running: bool,
}

#[cfg(windows)]
impl SecretHardenState {
    /// Queue a path for best-effort hardening. Returns true when the caller
    /// should start the single worker for this process.
    fn enqueue(&mut self, path: &Path, directory: bool, now: Instant) -> bool {
        let attempted = if directory {
            &self.directories
        } else {
            &self.files
        };
        let should_suppress = match attempted.get(path) {
            Some(SecretHardenAttempt::InFlight) => true,
            Some(SecretHardenAttempt::Succeeded(attempted_at)) => {
                now.saturating_duration_since(*attempted_at) < SECRET_HARDEN_CACHE_TTL
            }
            Some(SecretHardenAttempt::Failed(attempted_at)) => {
                now.saturating_duration_since(*attempted_at) < SECRET_HARDEN_FAILURE_BACKOFF
            }
            None => false,
        };
        if should_suppress {
            return false;
        }

        if directory {
            self.pending_directories.insert(path.to_path_buf());
        } else {
            self.pending_files.insert(path.to_path_buf());
        }
        if self.worker_running {
            false
        } else {
            self.worker_running = true;
            true
        }
    }
}

#[cfg(windows)]
static SECRET_HARDEN_STATE: LazyLock<Mutex<SecretHardenState>> =
    LazyLock::new(|| Mutex::new(SecretHardenState::default()));

mod active_pids;
pub use active_pids::{
    SessionCounts, SessionPresence, StreamingGuard, active_pids_dir, active_session_ids,
    find_active_session_id_by_pid, internal_pids_dir, mark_streaming, prune_active_pids_owned_by,
    register_active_pid, session_counts, session_is_internal, session_owned_elsewhere,
    session_presence, set_session_internal, streaming_pids_dir, streaming_session_ids,
    unmark_streaming, unregister_active_pid, user_session_counts, user_session_presence,
};

mod session_lease;
pub use session_lease::{
    SessionLease, SessionLeaseBlock, read_session_lease, remove_session_lease, session_lease_block,
    session_leases_dir, write_session_lease,
};

/// Serialize this crate's tests that mutate `JCODE_HOME`.
#[cfg(test)]
pub(crate) fn test_jcode_home_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Platform-aware runtime directory for sockets and ephemeral state.
///
/// - Linux: `$XDG_RUNTIME_DIR` (typically `/run/user/<uid>`)
/// - macOS: `$TMPDIR` (per-user, e.g. `/var/folders/xx/.../T/`)
/// - Fallback: `std::env::temp_dir()`
///
/// Can be overridden with `$JCODE_RUNTIME_DIR`.
pub fn runtime_dir() -> PathBuf {
    if let Ok(dir) = jcode_env::var("JCODE_RUNTIME_DIR") {
        return PathBuf::from(dir);
    }
    if let Ok(dir) = jcode_env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir);
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(dir) = jcode_env::var("TMPDIR") {
            return PathBuf::from(dir);
        }
    }

    let dir = fallback_runtime_dir();
    ensure_private_runtime_dir(&dir);
    dir
}

fn fallback_runtime_dir() -> PathBuf {
    std::env::temp_dir().join(format!("jcode-{}", runtime_user_discriminator()))
}

#[cfg(unix)]
fn runtime_user_discriminator() -> String {
    jcode_sys::geteuid().to_string()
}

#[cfg(not(unix))]
fn runtime_user_discriminator() -> String {
    let raw = jcode_env::var("USERNAME")
        .or_else(|_| jcode_env::var("USER"))
        .unwrap_or_else(|_| "user".to_string());
    let sanitized: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .take(64)
        .collect();
    if sanitized.is_empty() {
        "user".to_string()
    } else {
        sanitized
    }
}

fn ensure_private_runtime_dir(path: &Path) {
    let _ = std::fs::create_dir_all(path);
    #[cfg(unix)]
    {
        let _ = jcode_core::fs::set_directory_permissions_owner_only(path);
    }
}

pub fn jcode_dir() -> Result<PathBuf> {
    if let Ok(path) = jcode_env::var("JCODE_HOME") {
        return Ok(PathBuf::from(path));
    }

    let home = jcode_env::home_dir();
    if let Some(fallback) = test_binary_fallback_home(home.as_deref()) {
        return Ok(fallback);
    }
    let home = home.ok_or_else(|| anyhow::anyhow!("No home directory"))?;
    Ok(home.join(".jcode"))
}

fn is_test_binary() -> bool {
    if cfg!(test) {
        return true;
    }
    if jcode_env::var_os("NEXTEST").is_some() || jcode_env::var_os("NEXTEST_RUN_ID").is_some() {
        return true;
    }
    std::env::current_exe().ok().is_some_and(|path| {
        path.parent()
            .and_then(|parent| parent.file_name())
            .is_some_and(|name| name == "deps")
    })
}

fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn home_is_sandboxed(home: &Path) -> bool {
    #[cfg(unix)]
    if let Some(real_home) = jcode_sys::passwd_home_dir(jcode_sys::getuid()) {
        return !same_path(home, &real_home);
    }

    let temp = std::env::temp_dir();
    if home.starts_with(&temp) {
        return true;
    }
    match (home.canonicalize(), temp.canonicalize()) {
        (Ok(home), Ok(temp)) => home.starts_with(temp),
        _ => false,
    }
}

fn test_binary_fallback_home(home: Option<&Path>) -> Option<PathBuf> {
    if !is_test_binary() || home.is_some_and(home_is_sandboxed) {
        return None;
    }
    static FALLBACK: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    Some(
        FALLBACK
            .get_or_init(|| {
                let temp = std::env::temp_dir();
                prune_stale_test_homes(&temp);
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0);
                temp.join(format!("jcode-test-home-{}-{stamp}", std::process::id()))
            })
            .clone(),
    )
}

const TEST_HOME_PREFIX: &str = "jcode-test-home-";
const STALE_TEST_HOME_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

fn prune_stale_test_homes(temp: &Path) {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(TEST_HOME_PREFIX) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let stale = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_TEST_HOME_AGE);
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Whether `JCODE_HOME` redirects this process away from the user's real
/// `~/.jcode` directory.
///
/// Sandboxed runs must not consult machine-global resources, such as the macOS
/// Keychain, that cannot be redirected beneath `JCODE_HOME`.
pub fn running_with_sandboxed_home() -> bool {
    let Some(configured) = jcode_env::var_os("JCODE_HOME").map(PathBuf::from) else {
        return test_binary_fallback_home(jcode_env::home_dir().as_deref()).is_some();
    };
    let Some(default) = jcode_env::home_dir().map(|home| home.join(".jcode")) else {
        return true;
    };

    match (configured.canonicalize(), default.canonicalize()) {
        (Ok(configured), Ok(default)) => configured != default,
        _ => configured != default,
    }
}

#[cfg(test)]
mod jcode_dir_tests {
    use super::*;

    #[test]
    fn temp_home_is_already_sandboxed() {
        assert!(home_is_sandboxed(&std::env::temp_dir().join("jcode-home")));
    }

    #[cfg(unix)]
    #[test]
    fn real_passwd_home_is_not_sandboxed() {
        let real_home = jcode_sys::passwd_home_dir(jcode_sys::getuid()).expect("passwd home");
        assert!(!home_is_sandboxed(&real_home));
    }

    #[cfg(unix)]
    #[test]
    fn test_binary_redirects_real_home() {
        let real_home = jcode_sys::passwd_home_dir(jcode_sys::getuid()).expect("passwd home");
        let fallback = test_binary_fallback_home(Some(&real_home)).expect("fallback home");
        assert!(fallback.starts_with(std::env::temp_dir()));
        assert_ne!(fallback, real_home.join(".jcode"));
    }

    #[cfg(unix)]
    #[test]
    fn prune_stale_test_homes_removes_only_old_fallback_dirs() {
        let temp = tempfile::tempdir().expect("tempdir");
        let stale = temp.path().join("jcode-test-home-1-1");
        let fresh = temp.path().join("jcode-test-home-2-2");
        let unrelated = temp.path().join("unrelated");
        for dir in [&stale, &fresh, &unrelated] {
            std::fs::create_dir(dir).expect("create dir");
        }
        let old = std::time::SystemTime::now() - STALE_TEST_HOME_AGE * 2;
        std::fs::File::open(&stale)
            .expect("open stale")
            .set_modified(old)
            .expect("set mtime");

        prune_stale_test_homes(temp.path());

        assert!(!stale.exists());
        assert!(fresh.exists());
        assert!(unrelated.exists());
    }
}

pub fn logs_dir() -> Result<PathBuf> {
    Ok(jcode_dir()?.join("logs"))
}

/// Durable state directory for state that must survive reboots.
///
/// [`runtime_dir`] typically resolves to a tmpfs (for example
/// `/run/user/<uid>` on Linux) that is wiped on reboot, so it must only hold
/// sockets and truly ephemeral state. State that has to outlive a reboot,
/// such as swarm plans and member records, belongs here instead: it resolves
/// to `~/.jcode/state` (respecting `JCODE_HOME`).
///
/// When `JCODE_RUNTIME_DIR` is set (tests and sandboxed temp servers), it
/// takes precedence so isolated runs never touch the real jcode home.
pub fn durable_state_dir() -> PathBuf {
    if let Ok(dir) = jcode_env::var("JCODE_RUNTIME_DIR") {
        return PathBuf::from(dir).join("durable-state");
    }
    match jcode_dir() {
        Ok(dir) => dir.join("state"),
        Err(_) => runtime_dir().join("durable-state"),
    }
}

/// Resolve jcode's app-owned config directory.
///
/// Default location is the platform config dir + `jcode` (for example
/// `~/.config/jcode` on Linux). When `JCODE_HOME` is set, sandbox this under
/// `$JCODE_HOME/config/jcode` so self-dev/tests do not leak into the user's
/// real config directory.
pub fn app_config_dir() -> Result<PathBuf> {
    if let Ok(path) = jcode_env::var("JCODE_HOME") {
        return Ok(PathBuf::from(path).join("config").join("jcode"));
    }

    let config_dir =
        jcode_env::config_dir().ok_or_else(|| anyhow::anyhow!("No config directory found"))?;
    Ok(config_dir.join("jcode"))
}

/// Resolve a path under the user's home directory, but sandbox it under
/// `$JCODE_HOME/external/` when `JCODE_HOME` is set.
///
/// This keeps external provider auth files isolated during tests and sandboxed
/// runs without changing default on-disk locations for normal users.
pub fn user_home_path(relative: impl AsRef<Path>) -> Result<PathBuf> {
    let relative = relative.as_ref();
    if relative.is_absolute() {
        anyhow::bail!(
            "user_home_path expects a relative path, got {}",
            relative.display()
        );
    }

    if let Ok(path) = jcode_env::var("JCODE_HOME") {
        return Ok(PathBuf::from(path).join("external").join(relative));
    }

    let home = jcode_env::home_dir().ok_or_else(|| anyhow::anyhow!("No home directory"))?;
    Ok(home.join(relative))
}

/// Best-effort startup hardening for local config dirs that may store credentials.
///
/// This intentionally ignores failures so startup does not fail on exotic
/// filesystems, but it narrows exposure on typical Unix systems.
pub fn harden_user_config_permissions() {
    #[cfg(windows)]
    {
        if let Some(config_dir) = jcode_env::config_dir() {
            let jcode_config_dir = config_dir.join("jcode");
            if jcode_config_dir.exists() {
                schedule_windows_path_hardening(&jcode_config_dir, true);
            }
        }

        if let Ok(jcode_home) = jcode_dir()
            && jcode_home.exists()
        {
            schedule_windows_path_hardening(&jcode_home, true);
        }
        return;
    }

    #[cfg(not(windows))]
    {
        if let Some(config_dir) = jcode_env::config_dir() {
            let jcode_config_dir = config_dir.join("jcode");
            if jcode_config_dir.exists() {
                let _ = jcode_core::fs::set_directory_permissions_owner_only(&jcode_config_dir);
            }
        }

        if let Ok(jcode_home) = jcode_dir()
            && jcode_home.exists()
        {
            let _ = jcode_core::fs::set_directory_permissions_owner_only(&jcode_home);
        }
    }
}

/// Best-effort hardening for a secret-bearing file and its parent directory.
///
/// This is used before reading credential files so legacy permissive modes can
/// be tightened opportunistically.
pub fn harden_secret_file_permissions(path: &Path) {
    #[cfg(windows)]
    {
        harden_secret_file_permissions_windows(path);
        return;
    }

    #[cfg(not(windows))]
    {
        if let Some(parent) = path.parent() {
            let _ = jcode_core::fs::set_directory_permissions_owner_only(parent);
        }
        if path.exists() {
            let _ = jcode_core::fs::set_permissions_owner_only(path);
        }
    }
}

#[cfg(windows)]
fn harden_secret_file_permissions_windows(path: &Path) {
    // Windows ACL replacement is substantially more expensive than chmod and
    // security products can amplify it into seconds. Credential readers call
    // this helper frequently, including on the startup and TUI render paths.
    // Read-time hardening is opportunistic, while Jcode's own secret writes
    // harden synchronously below. Defer the opportunistic repair so first-frame
    // latency does not inherit multi-second SetNamedSecurityInfoW calls. The
    // worker coalesces repeated probes and retries paths after a short TTL.
    if let Some(parent) = path.parent() {
        schedule_windows_path_hardening(parent, true);
    }
    if path.exists() {
        schedule_windows_path_hardening(path, false);
    }
}

#[cfg(windows)]
fn schedule_windows_path_hardening(path: &Path, directory: bool) {
    let should_spawn = {
        let Ok(mut state) = SECRET_HARDEN_STATE.lock() else {
            return;
        };
        state.enqueue(path, directory, Instant::now())
    };

    if !should_spawn {
        return;
    }

    if std::thread::Builder::new()
        .name("jcode-windows-acl-harden".to_string())
        .spawn(|| {
            std::thread::sleep(SECRET_HARDEN_DEFER_DELAY);
            run_windows_hardening_worker();
        })
        .is_err()
        && let Ok(mut state) = SECRET_HARDEN_STATE.lock()
    {
        state.worker_running = false;
    }
}

#[cfg(windows)]
fn run_windows_hardening_worker() {
    loop {
        let (directories, files) = {
            let Ok(mut state) = SECRET_HARDEN_STATE.lock() else {
                return;
            };
            if state.pending_directories.is_empty() && state.pending_files.is_empty() {
                state.worker_running = false;
                return;
            }
            let directories = std::mem::take(&mut state.pending_directories);
            let files = std::mem::take(&mut state.pending_files);
            // Mark attempts before releasing the lock. Otherwise render-time
            // probes can requeue the same paths while a slow ACL call is in
            // flight, keeping the worker in an endless hardening loop.
            for path in &directories {
                state
                    .directories
                    .insert(path.clone(), SecretHardenAttempt::InFlight);
            }
            for path in &files {
                state
                    .files
                    .insert(path.clone(), SecretHardenAttempt::InFlight);
            }
            (directories, files)
        };

        let mut directory_results = Vec::with_capacity(directories.len());
        for path in &directories {
            let succeeded = jcode_core::fs::set_directory_permissions_owner_only(path).is_ok();
            directory_results.push((path.clone(), succeeded));
        }
        let mut file_results = Vec::with_capacity(files.len());
        for path in &files {
            let succeeded =
                !path.exists() || jcode_core::fs::set_permissions_owner_only(path).is_ok();
            file_results.push((path.clone(), succeeded));
        }

        let Ok(mut state) = SECRET_HARDEN_STATE.lock() else {
            return;
        };
        let completed_at = Instant::now();
        for (path, succeeded) in directory_results {
            state.directories.insert(
                path,
                if succeeded {
                    SecretHardenAttempt::Succeeded(completed_at)
                } else {
                    SecretHardenAttempt::Failed(completed_at)
                },
            );
        }
        for (path, succeeded) in file_results {
            state.files.insert(
                path,
                if succeeded {
                    SecretHardenAttempt::Succeeded(completed_at)
                } else {
                    SecretHardenAttempt::Failed(completed_at)
                },
            );
        }
        if state.pending_directories.is_empty() && state.pending_files.is_empty() {
            state.worker_running = false;
            return;
        }
        // New paths arrived while the ACL calls were running. Process them in
        // this worker without another startup delay.
        drop(state);
    }
}

/// Validate an external auth file managed by another tool before reading it.
///
/// jcode intentionally avoids mutating these files. We also reject obvious risky
/// cases like symlinks so a remembered trust decision stays bound to a real file
/// path rather than an arbitrary redirect.
pub fn validate_external_auth_file(path: &Path) -> Result<PathBuf> {
    let metadata = std::fs::symlink_metadata(path).map_err(|e| {
        anyhow::anyhow!(
            "Failed to inspect external auth file {}: {}",
            path.display(),
            e
        )
    })?;
    if metadata.file_type().is_symlink() {
        anyhow::bail!(
            "Refusing to read external auth file via symlink: {}",
            path.display()
        );
    }
    if !metadata.is_file() {
        anyhow::bail!(
            "External auth path is not a regular file: {}",
            path.display()
        );
    }
    std::fs::canonicalize(path).map_err(|e| {
        anyhow::anyhow!(
            "Failed to canonicalize external auth file {}: {}",
            path.display(),
            e
        )
    })
}

pub fn ensure_dir(path: &Path) -> Result<()> {
    if !path.exists() {
        std::fs::create_dir_all(path)?;
        jcode_core::fs::set_directory_permissions_owner_only(path)?;
    }
    Ok(())
}

pub fn write_text_secret(path: &Path, content: &str) -> Result<()> {
    write_bytes_inner(path, content.as_bytes(), true, true)
}

pub fn upsert_env_file_value(path: &Path, env_key: &str, value: Option<&str>) -> Result<()> {
    let mut key_bytes = env_key.bytes();
    let key_is_safe = key_bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && key_bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if !key_is_safe {
        anyhow::bail!("invalid environment variable name");
    }
    if value.is_some_and(|value| value.contains(['\r', '\n'])) {
        anyhow::bail!("environment variable value cannot contain a newline");
    }

    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let prefix = format!("{}=", env_key);

    let mut lines = Vec::new();
    let mut replaced = false;
    for line in existing.lines() {
        if line.starts_with(&prefix) {
            replaced = true;
            if let Some(value) = value {
                lines.push(format!("{}={}", env_key, value));
            }
        } else {
            lines.push(line.to_string());
        }
    }

    if !replaced && let Some(value) = value {
        lines.push(format!("{}={}", env_key, value));
    }

    let mut content = lines.join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    write_text_secret(path, &content)
}

pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    write_json_inner(path, value, true, false)
}

pub fn write_json_secret<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    write_json_inner(path, value, true, true)
}

/// Fast JSON write: atomic rename but no fsync. Good for frequent saves where
/// durability on power loss is not critical (e.g., session saves during tool execution).
/// Data is still safe against process crashes (atomic rename protects against partial writes).
pub fn write_json_fast<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    write_json_inner(path, value, false, false)
}

/// Atomically write raw bytes to `path` (temp file + rename), fsync'd for
/// durability. Used for editing user config files where a torn write would be
/// catastrophic.
pub fn write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    write_bytes_inner(path, bytes, true, false)
}

fn write_json_inner<T: Serialize + ?Sized>(
    path: &Path,
    value: &T,
    durable: bool,
    secret: bool,
) -> Result<()> {
    // Serialize directly into the atomic temporary file. Materializing the
    // entire JSON document first duplicates large transcripts and picker indexes
    // on every save and leaves those transient allocations in allocator arenas.
    write_atomic_inner(path, durable, secret, |writer| {
        serde_json::to_writer(writer, value)?;
        Ok(())
    })
}

fn write_bytes_inner(path: &Path, bytes: &[u8], durable: bool, secret: bool) -> Result<()> {
    write_atomic_inner(path, durable, secret, |writer| {
        writer.write_all(bytes)?;
        Ok(())
    })
}

fn write_atomic_inner(
    path: &Path,
    durable: bool,
    secret: bool,
    write: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> Result<()>,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
        if secret {
            // Writes remain strict even though read-time legacy repair is
            // deferred on Windows. Harden the container before any secret
            // bytes are created so a permissive inherited ACL is never
            // published, even briefly.
            jcode_core::fs::set_directory_permissions_owner_only(parent)?;
        }
    }

    let pid = std::process::id();
    let nonce: u64 = rand::random();
    let tmp_path = path.with_extension(format!("tmp.{}.{}", pid, nonce));

    let result = (|| -> Result<()> {
        let file = std::fs::File::create(&tmp_path)?;
        if secret {
            jcode_core::fs::set_permissions_owner_only(&tmp_path)?;
        }
        let mut writer = std::io::BufWriter::new(file);
        write(&mut writer)?;
        let file = writer
            .into_inner()
            .map_err(|e| anyhow::anyhow!("flush failed: {}", e))?;

        if durable {
            file.sync_all()?;
        }

        if path.exists() {
            let bak_path = path.with_extension("bak");
            if secret {
                jcode_core::fs::set_permissions_owner_only(path)?;
            }
            // Preserve the previous version as .bak without ever leaving the
            // primary path missing. On Unix, rename(tmp, path) atomically
            // replaces the destination, so the backup can be a hard link to
            // the old inode: concurrent readers always see either the old or
            // the new content, never ENOENT. (The old rename-away approach
            // opened a window where the primary did not exist, which made
            // concurrent load-all style readers silently drop entries, e.g.
            // self-dev build requests "disappearing" from the queue.)
            #[cfg(unix)]
            {
                let _ = std::fs::remove_file(&bak_path);
                let _ = std::fs::hard_link(path, &bak_path);
            }
            // On Windows, rename fails when the destination exists, so the
            // primary must be moved away first; the brief missing window is
            // unavoidable without platform-specific replace APIs.
            #[cfg(not(unix))]
            {
                let _ = std::fs::remove_file(&bak_path);
                let _ = std::fs::rename(path, &bak_path);
            }
            if secret && bak_path.exists() {
                jcode_core::fs::set_permissions_owner_only(&bak_path)?;
            }
        }

        std::fs::rename(&tmp_path, path)?;
        if secret {
            jcode_core::fs::set_permissions_owner_only(path)?;
        }

        #[cfg(unix)]
        if durable
            && let Some(parent) = path.parent()
            && let Ok(dir) = std::fs::File::open(parent)
        {
            let _ = dir.sync_all();
        }

        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }

    result
}

#[cfg(test)]
mod atomic_write_tests;

pub enum StorageRecoveryEvent<'a> {
    CorruptPrimary {
        path: &'a Path,
        error: &'a serde_json::Error,
    },
    RecoveredFromBackup {
        backup_path: &'a Path,
    },
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    read_json_with_recovery_handler(path, |event| match event {
        StorageRecoveryEvent::CorruptPrimary { path, error } => {
            eprintln!(
                "Corrupt JSON at {}, trying backup: {}",
                path.display(),
                error
            );
        }
        StorageRecoveryEvent::RecoveredFromBackup { backup_path } => {
            eprintln!("Recovered from backup: {}", backup_path.display());
        }
    })
}

pub fn read_json_with_recovery_handler<T, F>(path: &Path, mut on_recovery: F) -> Result<T>
where
    T: DeserializeOwned,
    F: FnMut(StorageRecoveryEvent<'_>),
{
    let data = std::fs::read_to_string(path)?;
    match serde_json::from_str(&data) {
        Ok(val) => Ok(val),
        Err(e) => {
            let bak_path = path.with_extension("bak");
            if bak_path.exists() {
                on_recovery(StorageRecoveryEvent::CorruptPrimary { path, error: &e });
                let bak_data = std::fs::read_to_string(&bak_path)?;
                match serde_json::from_str(&bak_data) {
                    Ok(val) => {
                        on_recovery(StorageRecoveryEvent::RecoveredFromBackup {
                            backup_path: &bak_path,
                        });
                        let _ = std::fs::copy(&bak_path, path);
                        Ok(val)
                    }
                    Err(bak_err) => Err(anyhow::anyhow!(
                        "Corrupt JSON at {} ({}), backup also corrupt ({})",
                        path.display(),
                        e,
                        bak_err
                    )),
                }
            } else {
                Err(anyhow::anyhow!("Corrupt JSON at {}: {}", path.display(), e))
            }
        }
    }
}

/// Fast append of a single JSON value followed by a newline.
/// Intended for append-only journals where per-write fsync is not required.
///
/// The entire line (value + trailing newline) is serialized into one buffer
/// and appended with a single `write_all`. Streaming the serializer straight
/// into the file issued many small writes, so a concurrent reader (or a
/// process killed mid-append) could observe a torn half-line, and two
/// concurrent appenders could interleave fragments. A single `O_APPEND` write
/// of the complete line keeps each journal line intact.
pub fn append_json_line_fast<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }

    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(&line)?;
    Ok(())
}

#[cfg(all(test, windows))]
mod windows_hardening_tests {
    use super::*;

    #[test]
    fn first_path_starts_one_worker_and_repeated_paths_are_coalesced() {
        let mut state = SecretHardenState::default();
        let now = Instant::now();
        let directory = Path::new(r"C:\Users\test\.jcode");
        let file = directory.join("auth.json");

        assert!(state.enqueue(directory, true, now));
        assert!(!state.enqueue(directory, true, now));
        assert!(!state.enqueue(&file, false, now));
        assert!(state.worker_running);
        assert_eq!(state.pending_directories.len(), 1);
        assert_eq!(state.pending_files.len(), 1);
    }

    #[test]
    fn recently_attempted_paths_are_not_requeued() {
        let mut state = SecretHardenState::default();
        let attempted_at = Instant::now();
        let file = PathBuf::from(r"C:\Users\test\.jcode\auth.json");
        state
            .files
            .insert(file.clone(), SecretHardenAttempt::Succeeded(attempted_at));

        assert!(!state.enqueue(&file, false, attempted_at));
        assert!(!state.worker_running);
        assert!(state.pending_files.is_empty());
    }

    #[test]
    fn failed_paths_retry_after_shorter_backoff() {
        let mut state = SecretHardenState::default();
        let attempted_at = Instant::now();
        let file = PathBuf::from(r"C:\Users\test\.jcode\auth.json");
        state
            .files
            .insert(file.clone(), SecretHardenAttempt::Failed(attempted_at));

        assert!(!state.enqueue(&file, false, attempted_at));
        let retry_at = attempted_at + SECRET_HARDEN_FAILURE_BACKOFF;
        assert!(state.enqueue(&file, false, retry_at));
    }

    #[test]
    fn in_flight_paths_are_not_requeued() {
        let mut state = SecretHardenState::default();
        let now = Instant::now();
        let file = PathBuf::from(r"C:\Users\test\.jcode\auth.json");
        state
            .files
            .insert(file.clone(), SecretHardenAttempt::InFlight);

        assert!(!state.enqueue(&file, false, now));
        assert!(state.pending_files.is_empty());
    }
}

/// Touch a throttle/activity stamp file with a non-empty payload so its mtime
/// advances reliably on all filesystems (including Windows, where writing `b""`
/// truncates without issuing a `WriteFile` call).
pub fn touch_stamp(path: &Path) -> std::io::Result<()> {
    std::fs::write(path, b"1")
}

#[cfg(test)]
mod env_file_tests {
    use super::*;

    #[test]
    fn env_upsert_rejects_key_and_value_injection() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("provider.env");

        assert!(upsert_env_file_value(&path, "SAFE_KEY", Some("safe-value")).is_ok());
        assert_eq!(
            std::fs::read_to_string(&path).expect("saved env"),
            "SAFE_KEY=safe-value\n"
        );
        assert!(upsert_env_file_value(&path, "SAFE_KEY\nINJECTED", Some("x")).is_err());
        assert!(upsert_env_file_value(&path, "SAFE_KEY", Some("x\nINJECTED=y")).is_err());
        assert!(upsert_env_file_value(&path, "BAD=KEY", Some("x")).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).expect("unchanged env"),
            "SAFE_KEY=safe-value\n"
        );
    }

    #[test]
    fn touch_stamp_writes_non_empty_payload_and_updates_mtime() {
        let temp = tempfile::tempdir().expect("temp dir");
        let marker = temp.path().join("throttle.stamp");

        touch_stamp(&marker).expect("touch stamp");
        let data = std::fs::read(&marker).expect("read stamp");
        assert!(!data.is_empty(), "stamp payload must be non-empty");

        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&marker)
            .and_then(|file| file.set_modified(past))
            .expect("backdate stamp");
        let old_mtime = std::fs::metadata(&marker)
            .and_then(|meta| meta.modified())
            .expect("old mtime");

        touch_stamp(&marker).expect("re-touch stamp");
        let new_mtime = std::fs::metadata(&marker)
            .and_then(|meta| meta.modified())
            .expect("new mtime");
        assert!(
            new_mtime > old_mtime,
            "expected mtime to advance after touch_stamp (old={old_mtime:?}, new={new_mtime:?})"
        );
    }
}
