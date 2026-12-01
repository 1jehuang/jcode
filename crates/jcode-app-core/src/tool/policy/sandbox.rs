//! Purpose: Decide whether a session requires OS filesystem-write containment, probe the platform backend once, and build the contained shell command (macOS sandbox-exec; Linux Landlock, unqualified).
//! Invariants: Off builds exactly `bash`; Required with no available backend fails before any spawn; only filesystem writes are contained, never reads or network.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/sandbox.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/roots.rs
//! ├── crates/jcode-app-core/src/tool/policy/sandbox_tests.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── external: anyhow [runtime]
//! ├── external: libc [runtime, linux]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/policy/sandbox.rs
//! ├── crates/jcode-app-core/src/tool/bash.rs
//! ├── crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/policy/mod.rs
//! └── crates/jcode-app-core/src/tool/policy/sandbox_tests.rs

use super::super::ToolOutput;
use super::roots::{self, RootAccess};
use anyhow::Result;
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
use std::sync::OnceLock;

/// Required when the session has access roots or the daemon runs with
/// `JCODE_SANDBOX=required`.
pub(crate) fn required(session: &str) -> bool {
    env_requires(std::env::var("JCODE_SANDBOX").ok().as_deref())
        || roots::roots_revision(session) > 0
}

/// Unset, empty or `off` is Off. Any other value, including a typo, is Required.
pub(super) fn env_requires(value: Option<&str>) -> bool {
    !value
        .map(str::trim)
        .is_none_or(|v| v.is_empty() || v.eq_ignore_ascii_case("off"))
}

/// Tools with effects outside the contained shell. Refused under Required.
pub(crate) fn uncontained_tool(name: &str, custom: bool) -> bool {
    custom
        || name.starts_with("mcp__")
        || name.starts_with("schedule")
        || matches!(
            name,
            "apply_patch"
                | "lsp"
                | "open"
                | "macos_computer_use"
                | "browser"
                | "mcp"
                | "mcp_call"
                | "swarm"
                | "codemode"
                | "selfdev"
                | "desktop_selfdev"
                | "debug_socket"
        )
}

/// Under Required, an in-process write must land inside the working dir or a
/// write root. Symlinks are resolved so a link inside the working dir cannot
/// point the write elsewhere.
pub(crate) fn write_contained(session: &str, working_dir: Option<&Path>, path: &Path) -> bool {
    let Some(target) = canonical_target(path) else {
        return false;
    };
    working_dir
        .and_then(|wd| wd.canonicalize().ok())
        .is_some_and(|wd| target.starts_with(wd))
        || roots::roots_allow(session, &target, true) == Some(true)
}

// Mirrors roots::canonical_target: canonicalize the deepest existing ancestor.
// A `..` that does not resolve is refused.
fn canonical_target(path: &Path) -> Option<PathBuf> {
    if path.components().any(|c| c == Component::ParentDir) {
        return path.canonicalize().ok();
    }
    let mut base = path;
    let mut rest = Vec::new();
    loop {
        if let Ok(mut out) = base.canonicalize() {
            out.extend(rest.iter().rev());
            return Some(out);
        }
        rest.push(base.file_name()?);
        base = base.parent()?;
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SandboxPlan {
    backend: &'static str,
    /// Canonical directories the shell may write beneath.
    pub(super) writable: Vec<PathBuf>,
    #[cfg(target_os = "linux")]
    ruleset: std::sync::Arc<std::os::fd::OwnedFd>,
}

/// `Ok(None)` when Off. Under Required, fails with
/// `sandbox_required_unavailable` before the caller spawns anything.
pub(crate) fn prepare(
    session: &str,
    working_dir: Option<&Path>,
    scratch_dir: impl FnOnce() -> Option<PathBuf>,
) -> Result<Option<SandboxPlan>> {
    if !required(session) {
        return Ok(None);
    }
    let backend =
        probe().map_err(|reason| anyhow::anyhow!("sandbox_required_unavailable: {reason}"))?;
    let working_dir = match working_dir {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let write_roots = roots::session_roots(session)
        .into_iter()
        .filter(|root| root.access == RootAccess::Write)
        .map(|root| root.path);
    let mut writable: Vec<PathBuf> = [Some(working_dir), scratch_dir(), Some("/dev".into())]
        .into_iter()
        .flatten()
        .chain(write_roots)
        .chain(platform_writable())
        .filter_map(|dir| dir.canonicalize().ok())
        .collect();
    writable.sort();
    writable.dedup();
    Ok(Some(SandboxPlan {
        backend,
        #[cfg(target_os = "linux")]
        ruleset: std::sync::Arc::new(landlock::ruleset(&writable)?),
        writable,
    }))
}

/// The shell program: plain `bash` when Off; otherwise bash inside the backend.
/// Children inherit the confinement.
#[cfg(unix)]
pub(crate) fn shell_command(plan: Option<&SandboxPlan>) -> Command {
    let Some(plan) = plan else {
        return Command::new("bash");
    };
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new(SANDBOX_EXEC);
        cmd.arg("-p").arg(sbpl_profile(&plan.writable)).arg("bash");
        cmd
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("bash");
        let ruleset = std::sync::Arc::clone(&plan.ruleset);
        unsafe {
            cmd.pre_exec(move || landlock::restrict_self(ruleset.as_raw_fd()));
        }
        cmd
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        // prepare() never returns a plan here; refuse rather than run bare.
        let _ = plan;
        Command::new("/nonexistent/jcode-sandbox-unavailable")
    }
}

impl SandboxPlan {
    pub(crate) fn report(&self) -> Value {
        json!({
            "backend": self.backend,
            "filesystem_write": "contained",
            "filesystem_read": "not_contained",
            "network": "not_contained",
        })
    }
}

/// Adds `metadata.sandbox` under Required; Off leaves the output untouched.
pub(crate) fn annotate(mut output: ToolOutput, plan: Option<&SandboxPlan>) -> ToolOutput {
    if let Some(plan) = plan {
        let metadata = output.metadata.get_or_insert_with(|| json!({}));
        if let Some(map) = metadata.as_object_mut() {
            map.insert("sandbox".into(), plan.report());
        }
    }
    output
}

#[cfg(test)]
thread_local! {
    pub(super) static FORCE_UNAVAILABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn probe() -> Result<&'static str, String> {
    #[cfg(test)]
    if FORCE_UNAVAILABLE.with(|forced| forced.get()) {
        return Err("forced unavailable by test".into());
    }
    static PROBE: OnceLock<Result<&'static str, String>> = OnceLock::new();
    PROBE
        .get_or_init(|| {
            let result = probe_backend();
            crate::logging::info(&format!("sandbox probe: {result:?}"));
            result
        })
        .clone()
}

#[cfg(target_os = "macos")]
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Runs a real contained command: a sandboxed daemon that cannot apply a
/// nested profile fails here instead of at the first tool call.
#[cfg(target_os = "macos")]
fn probe_backend() -> Result<&'static str, String> {
    let status = Command::new(SANDBOX_EXEC)
        .arg("-p")
        .arg(sbpl_profile(&[PathBuf::from("/dev")]))
        .arg("/usr/bin/true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("{SANDBOX_EXEC}: {e}"))?;
    if status.success() {
        Ok("macos_sandbox_exec")
    } else {
        Err(format!("{SANDBOX_EXEC} probe exited with {status}"))
    }
}

// shortcut: Landlock code compiles but is never selected; flip this to
// Ok("linux_landlock") after the sandbox tests pass on a Linux host.
#[cfg(target_os = "linux")]
fn probe_backend() -> Result<&'static str, String> {
    match landlock::abi() {
        Some(abi) if abi >= 3 => Err(format!("backend not qualified (landlock ABI {abi})")),
        _ => Err("landlock ABI >= 3 unavailable".into()),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn probe_backend() -> Result<&'static str, String> {
    Err(if cfg!(windows) {
        "no qualified Windows backend".into()
    } else {
        "no qualified backend for this platform".into()
    })
}

/// macOS per-user temp dir: `mktemp` and Apple tools write there and ignore
/// TMPDIR.
#[cfg(target_os = "macos")]
fn platform_writable() -> Option<PathBuf> {
    let mut buf = vec![0u8; 1024];
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if len == 0 || len > buf.len() {
        return None;
    }
    buf.truncate(len - 1);
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
}

#[cfg(not(target_os = "macos"))]
fn platform_writable() -> Option<PathBuf> {
    None
}

/// Deny every file write, then allow beneath each canonical directory.
#[cfg(any(target_os = "macos", test))]
pub(super) fn sbpl_profile(writable: &[PathBuf]) -> String {
    let mut profile =
        String::from("(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write*");
    for dir in writable {
        profile.push_str(" (subpath \"");
        profile.push_str(&sbpl_escape(&dir.to_string_lossy()));
        profile.push_str("\")");
    }
    profile.push_str(")\n");
    profile
}

/// SBPL string literal: backslash and double quote are escaped.
#[cfg(any(target_os = "macos", test))]
pub(super) fn sbpl_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// <linux/landlock.h> subset. Requires ABI >= 3 (REFER and TRUNCATE handled).
#[cfg(target_os = "linux")]
mod landlock {
    use std::io::{Error, Result};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::PathBuf;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    const CREATE_RULESET_VERSION: u32 = 1;
    const RULE_PATH_BENEATH: u32 = 1;
    // WRITE_FILE, REMOVE_DIR, REMOVE_FILE, MAKE_CHAR..MAKE_SYM, REFER, TRUNCATE.
    const WRITE_ACCESS: u64 = (1 << 1) | (1 << 4) | (1 << 5) | (0x7f << 6) | (1 << 13) | (1 << 14);

    pub(super) fn abi() -> Option<i64> {
        let abi = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<RulesetAttr>(),
                0usize,
                CREATE_RULESET_VERSION,
            )
        };
        (abi > 0).then_some(abi)
    }

    pub(super) fn ruleset(writable: &[PathBuf]) -> Result<OwnedFd> {
        let attr = RulesetAttr {
            handled_access_fs: WRITE_ACCESS,
        };
        let fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr as *const RulesetAttr,
                std::mem::size_of::<RulesetAttr>(),
                0u32,
            )
        };
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        let ruleset = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        for dir in writable {
            let parent = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
                .open(dir)?;
            let rule = PathBeneathAttr {
                allowed_access: WRITE_ACCESS,
                parent_fd: parent.as_raw_fd(),
            };
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    ruleset.as_raw_fd(),
                    RULE_PATH_BENEATH,
                    &rule as *const PathBeneathAttr,
                    0u32,
                )
            };
            if rc != 0 {
                return Err(Error::last_os_error());
            }
        }
        Ok(ruleset)
    }

    /// Runs in the forked child before exec: raw syscalls only.
    pub(super) fn restrict_self(ruleset: i32) -> Result<()> {
        unsafe {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::syscall(libc::SYS_landlock_restrict_self, ruleset, 0u32) != 0
            {
                return Err(Error::last_os_error());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "sandbox_tests.rs"]
mod tests;
