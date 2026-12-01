//! Purpose: Hold per-session, revisioned access roots and admit their changes through an inert two-step stage/commit transaction.
//! Invariants: Staging never loads or executes config; commit publishes only if identity and revision are unchanged; children only receive subsets; sessions without roots return None.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/roots.rs
//! ├── crates/jcode-app-core/src/tool/policy/roots_tests.rs
//! ├── external: libc [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/policy/roots.rs
//! ├── crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/policy/mod.rs
//! └── crates/jcode-app-core/src/tool/policy/roots_tests.rs

use std::collections::HashMap;
use std::fs::Metadata;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, RwLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RootAccess {
    Read,
    Write,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RootEntry {
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
    pub access: RootAccess,
    /// Hooks, MCP, skills and instructions under the root load only when a
    /// separate trust decision set this.
    pub config_discovery: bool,
}

/// A staged addition. Holding it changes nothing.
#[derive(Clone, Debug)]
pub(crate) struct StagedRoot {
    session: String,
    requested: PathBuf,
    entry: RootEntry,
    /// Config sources a trust decision would cover. Listed by existence only.
    pub config_candidates: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RootError {
    Io(String),
    NotDirectory(PathBuf),
    NetworkFilesystem(String),
    /// Identity or revision changed since staging; previous roots kept.
    Conflict(String),
}

#[derive(Default)]
struct SessionRoots {
    revision: u64,
    entries: Vec<RootEntry>,
}

static ROOTS: LazyLock<RwLock<HashMap<String, SessionRoots>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

// Relative to the root. Names follow jcode and Claude-compatible layouts.
const CONFIG_CANDIDATES: &[&str] = &[
    ".jcode",
    ".claude/settings.json",
    ".claude/skills",
    ".mcp.json",
    "AGENTS.md",
    "CLAUDE.md",
];

#[cfg(unix)]
fn identity(meta: &Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

// shortcut: no dev/ino off Unix, so commit cannot detect a swap there; add
// a file-index identity before enabling roots on Windows.
#[cfg(not(unix))]
fn identity(_meta: &Metadata) -> (u64, u64) {
    (0, 0)
}

pub(crate) fn is_network_fstype(name: &str) -> bool {
    matches!(
        name,
        "nfs" | "smbfs" | "afpfs" | "webdav" | "cifs" | "smb2" | "nfs4"
    )
}

/// Filesystem type name when the platform exposes one; None means unknown.
#[cfg(target_os = "macos")]
fn fstype(path: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is NUL-terminated and st is a valid out-pointer.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    // SAFETY: the kernel NUL-terminates f_fstypename.
    let name = unsafe { std::ffi::CStr::from_ptr(st.f_fstypename.as_ptr()) };
    Some(name.to_string_lossy().into_owned())
}

#[cfg(target_os = "linux")]
fn fstype(path: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is NUL-terminated and st is a valid out-pointer.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(
        match st.f_type as u64 {
            0x6969 => "nfs",
            0x517B => "smbfs",
            0xFF53_4D42 => "cifs",
            0xFE53_4D42 => "smb2",
            _ => "local",
        }
        .into(),
    )
}

// Not detectable without a new dependency on other platforms.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn fstype(_path: &Path) -> Option<String> {
    None
}

fn resolve(requested: &Path, access: RootAccess) -> Result<RootEntry, RootError> {
    let path = requested
        .canonicalize()
        .map_err(|e| RootError::Io(format!("{}: {e}", requested.display())))?;
    let meta = std::fs::metadata(&path).map_err(|e| RootError::Io(e.to_string()))?;
    if !meta.is_dir() {
        return Err(RootError::NotDirectory(path));
    }
    if let Some(fs) = fstype(&path).filter(|fs| is_network_fstype(fs)) {
        return Err(RootError::NetworkFilesystem(fs));
    }
    let (dev, ino) = identity(&meta);
    Ok(RootEntry {
        path,
        dev,
        ino,
        access,
        config_discovery: false,
    })
}

pub(crate) fn roots_revision(session: &str) -> u64 {
    let roots = ROOTS.read().unwrap_or_else(|e| e.into_inner());
    roots.get(session).map_or(0, |r| r.revision)
}

pub(crate) fn session_roots(session: &str) -> Vec<RootEntry> {
    let roots = ROOTS.read().unwrap_or_else(|e| e.into_inner());
    roots
        .get(session)
        .map(|r| r.entries.clone())
        .unwrap_or_default()
}

/// Canonicalize and identify `path` without touching session state or loading
/// anything under it.
pub(crate) fn stage_add(
    session: &str,
    path: &Path,
    access: RootAccess,
) -> Result<StagedRoot, RootError> {
    let entry = resolve(path, access)?;
    let config_candidates = CONFIG_CANDIDATES
        .iter()
        .map(|rel| entry.path.join(rel))
        .filter(|p| p.symlink_metadata().is_ok())
        .collect();
    Ok(StagedRoot {
        session: session.into(),
        requested: path.into(),
        entry,
        config_candidates,
    })
}

/// Publish a staged root. Returns the new revision.
pub(crate) fn commit(
    staged: StagedRoot,
    expected_revision: u64,
    trust_config: bool,
) -> Result<u64, RootError> {
    let now = resolve(&staged.requested, staged.entry.access)
        .map_err(|e| RootError::Conflict(format!("{e:?}")))?;
    if (&now.path, now.dev, now.ino) != (&staged.entry.path, staged.entry.dev, staged.entry.ino) {
        return Err(RootError::Conflict(format!(
            "{} changed identity since staging",
            staged.requested.display()
        )));
    }
    let mut roots = ROOTS.write().unwrap_or_else(|e| e.into_inner());
    let state = roots.entry(staged.session).or_default();
    if state.revision != expected_revision {
        return Err(RootError::Conflict(format!(
            "revision {} != expected {expected_revision}",
            state.revision
        )));
    }
    let entry = RootEntry {
        config_discovery: trust_config,
        ..now
    };
    state.entries.retain(|e| e.path != entry.path);
    state.entries.push(entry);
    state.revision += 1;
    Ok(state.revision)
}

/// Replace `child`'s roots with the parent roots named in `subset`, at no more
/// than the requested and parent access. Unknown paths are dropped.
pub(crate) fn inherit(parent: &str, child: &str, subset: &[(PathBuf, RootAccess)]) -> u64 {
    let mut roots = ROOTS.write().unwrap_or_else(|e| e.into_inner());
    let entries: Vec<RootEntry> = roots
        .get(parent)
        .map(|p| {
            p.entries
                .iter()
                .filter_map(|e| {
                    let (_, want) = subset.iter().find(|(path, _)| *path == e.path)?;
                    Some(RootEntry {
                        access: e.access.min(*want),
                        ..e.clone()
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let state = roots.entry(child.into()).or_default();
    state.entries = entries;
    state.revision += 1;
    state.revision
}

/// Canonical form of a possibly missing path: canonicalize the deepest
/// existing ancestor and append the rest. `..` after that point is refused.
fn canonical_target(path: &Path) -> Option<PathBuf> {
    let mut base = path;
    let mut rest = Vec::new();
    loop {
        if let Ok(c) = base.canonicalize() {
            let mut out = c;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Some(out);
        }
        let name = base.file_name()?;
        rest.push(name.to_owned());
        base = base.parent()?;
    }
}

/// None when the session has no roots (today's behaviour); otherwise whether
/// a root admits `path` for the requested access.
/// A child given an empty subset still has roots: it gets the working dir only.
pub(crate) fn roots_allow(session: &str, path: &Path, write: bool) -> Option<bool> {
    if roots_revision(session) == 0 {
        return None;
    }
    let entries = session_roots(session);
    if path.components().any(|c| c == Component::ParentDir) {
        // Lexical `..` could escape after a missing component; fail closed.
        let Ok(c) = path.canonicalize() else {
            return Some(false);
        };
        return roots_allow(session, &c, write);
    }
    let Some(target) = canonical_target(path) else {
        return Some(false);
    };
    Some(
        entries
            .iter()
            .any(|e| target.starts_with(&e.path) && (!write || e.access == RootAccess::Write)),
    )
}

#[cfg(test)]
pub(crate) fn clear_roots(session: &str) {
    ROOTS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session);
}

#[cfg(test)]
#[path = "roots_tests.rs"]
mod tests;
