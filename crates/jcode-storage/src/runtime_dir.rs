//! Canonical runtime directory resolution, fail-closed directory preparation,
//! client-side socket-path validation, and Unix `sun_path` length checks.

use std::io;
use std::path::{Component, Path, PathBuf};

/// Platform-aware runtime directory path for sockets and ephemeral state,
/// without creating or modifying the filesystem.
///
/// Precedence (never reads `$TMPDIR` on Unix):
/// 1. `$JCODE_RUNTIME_DIR` (if set and non-empty)
/// 2. `$XDG_RUNTIME_DIR` (if set and non-empty)
/// 3. macOS: `confstr(_CS_DARWIN_USER_TEMP_DIR)/jcode` (falling back to
///    `/tmp/jcode-<euid>` if `confstr` fails)
/// 4. Other Unix: `/tmp/jcode-<euid>`
/// 5. Windows: `%TEMP%\jcode-<user>`
pub fn resolve_runtime_dir() -> PathBuf {
    resolve_runtime_dir_inner().0
}

/// Platform-aware runtime directory for sockets and ephemeral state.
///
/// Uses the same precedence as [`resolve_runtime_dir`]. When using the
/// platform-default directory (neither `$JCODE_RUNTIME_DIR` nor
/// `$XDG_RUNTIME_DIR` is set), attempts to ensure the directory exists as an
/// owner-checked `0700` directory on Unix (or owner-only ACL on Windows).
/// Security-sensitive callers that bind, lock, or connect must call
/// [`prepare_runtime_dir`], [`ensure_runtime_or_custom_dir`],
/// [`ensure_runtime_subdir`], or [`validate_runtime_socket_path`] so failures
/// are never ignored.
pub fn runtime_dir() -> PathBuf {
    let (dir, managed_default) = resolve_runtime_dir_inner();
    if managed_default && ensure_private_runtime_dir(&dir).is_err() {
        // Callers that bind, lock, or connect fail closed via the fallible
        // helpers above; `runtime_dir()` returns the canonical path without
        // mutating an untrusted target.
    }
    dir
}

/// Resolve and prepare the runtime directory fail-closed.
///
/// - For the jcode-managed platform default directory (`<DARWIN_USER_TEMP_DIR>/jcode`
///   or `/tmp/jcode-<euid>`), creates with `0700` and tightens permissive modes
///   when owned by the current effective user.
/// - For an explicit `$JCODE_RUNTIME_DIR` or `$XDG_RUNTIME_DIR`, creates with
///   `0700` if missing, and if it already exists refuses permissive modes
///   (`mode & 0o077 != 0`) without mutating user-chosen directory permissions.
pub fn prepare_runtime_dir() -> io::Result<PathBuf> {
    let (dir, managed_default) = resolve_runtime_dir_inner();
    ensure_runtime_root(&dir, managed_default)?;
    Ok(dir)
}

pub(crate) fn resolve_runtime_dir_inner() -> (PathBuf, bool) {
    if let Some(dir) = non_empty_env_path("JCODE_RUNTIME_DIR") {
        return (dir, false);
    }
    if let Some(dir) = non_empty_env_path("XDG_RUNTIME_DIR") {
        return (dir, false);
    }
    (default_platform_runtime_dir(), true)
}

pub(crate) fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    jcode_env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn default_platform_runtime_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Ok(base) = jcode_sys::darwin_user_temp_dir() {
            return base.join("jcode");
        }
        unix_fallback_runtime_dir()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        unix_fallback_runtime_dir()
    }
    #[cfg(not(unix))]
    {
        windows_fallback_runtime_dir()
    }
}

#[cfg(unix)]
fn unix_fallback_runtime_dir() -> PathBuf {
    PathBuf::from(format!("/tmp/jcode-{}", jcode_sys::geteuid()))
}

#[cfg(not(unix))]
fn windows_fallback_runtime_dir() -> PathBuf {
    std::env::temp_dir().join(format!("jcode-{}", runtime_user_discriminator()))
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

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExistingModePolicy {
    /// Tighten owned permissive directories via fd-pinned `fchmod(0o700)`.
    TightenOwned,
    /// Refuse permissive existing directories without mutating permissions.
    RejectPermissive,
}

fn ensure_runtime_root(path: &Path, managed_default: bool) -> io::Result<()> {
    if managed_default {
        ensure_private_runtime_dir(path)
    } else {
        ensure_explicit_runtime_dir(path)
    }
}

/// Ensure a jcode-managed runtime directory or subdirectory exists as a real,
/// owner-only (`0700` on Unix) directory.
///
/// Fails closed if `path` is a symlink, is not a directory, or (on Unix) is
/// owned by a different user. When `path` is an existing directory owned by
/// the current effective user with permissive modes, tightens it to `0700`
/// via the opened directory descriptor to avoid symlink/TOCTOU races.
pub fn ensure_private_runtime_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        ensure_runtime_dir_unix_for_uid(
            path,
            jcode_sys::geteuid(),
            ExistingModePolicy::TightenOwned,
        )
    }
    #[cfg(not(unix))]
    {
        ensure_private_runtime_dir_non_unix(path)
    }
}

/// Ensure an explicitly configured runtime directory (`$JCODE_RUNTIME_DIR` or
/// `$XDG_RUNTIME_DIR`) is safe for sockets and runtime state.
///
/// If `path` does not exist yet, creates it with mode `0700`. If `path`
/// already exists, refuses symlinks, non-directories, foreign ownership,
/// missing owner `rwx`, or group/world-writable permissions (`mode & 0o022 != 0`)
/// WITHOUT silently `chmod`ing the user-chosen directory.
pub fn ensure_explicit_runtime_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        ensure_runtime_dir_unix_for_uid(
            path,
            jcode_sys::geteuid(),
            ExistingModePolicy::RejectPermissive,
        )
    }
    #[cfg(not(unix))]
    {
        ensure_private_runtime_dir_non_unix(path)
    }
}

/// Ensure `dir` (which must be equal to or inside [`resolve_runtime_dir`])
/// exists with fail-closed `0700` owner-checked invariants on the runtime root
/// AND every intermediate subdirectory component between the runtime root and
/// `dir`.
pub fn ensure_runtime_subdir(dir: &Path) -> io::Result<()> {
    let (runtime_root, managed_default) = resolve_runtime_dir_inner();
    ensure_runtime_subdir_under(dir, &runtime_root, managed_default)
}

/// Ensure `dir` exists: if `dir` is equal to or under [`resolve_runtime_dir`],
/// enforces [`ensure_runtime_subdir`] on the runtime root and every relative
/// subdirectory component; otherwise falls back to `create_dir_all` for
/// user-specified custom paths outside the runtime directory.
pub fn ensure_runtime_or_custom_dir(dir: &Path) -> io::Result<()> {
    let (runtime_root, managed_default) = resolve_runtime_dir_inner();
    ensure_runtime_or_custom_dir_under(dir, &runtime_root, managed_default)
}

/// Same as [`ensure_runtime_or_custom_dir`] with an explicit runtime root
/// (useful for deterministic unit tests without mutating global env vars).
pub fn ensure_runtime_or_custom_dir_for_root(
    dir: &Path,
    runtime_root: &Path,
    managed_default: bool,
) -> io::Result<()> {
    ensure_runtime_or_custom_dir_under(dir, runtime_root, managed_default)
}

fn ensure_runtime_or_custom_dir_under(
    dir: &Path,
    runtime_root: &Path,
    managed_default: bool,
) -> io::Result<()> {
    if relative_runtime_subpath(dir, runtime_root).is_some() {
        ensure_runtime_subdir_under(dir, runtime_root, managed_default)
    } else {
        std::fs::create_dir_all(dir)
    }
}

fn ensure_runtime_subdir_under(
    dir: &Path,
    runtime_root: &Path,
    #[cfg_attr(not(unix), allow(unused_variables))] managed_default: bool,
) -> io::Result<()> {
    let Some(relative) = relative_runtime_subpath(dir, runtime_root) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "path {} is not inside runtime directory {}",
                dir.display(),
                runtime_root.display()
            ),
        ));
    };

    #[cfg(unix)]
    {
        ensure_runtime_subdir_unix_for_uid(
            runtime_root,
            &relative,
            jcode_sys::geteuid(),
            if managed_default {
                ExistingModePolicy::TightenOwned
            } else {
                ExistingModePolicy::RejectPermissive
            },
        )
    }
    #[cfg(not(unix))]
    {
        ensure_private_runtime_dir_non_unix(runtime_root)?;
        let mut current = runtime_root.to_path_buf();
        for component in relative.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(segment) => {
                    current.push(segment);
                    ensure_private_runtime_dir_non_unix(&current)?;
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "runtime subdirectory contains disallowed path component: {}",
                            dir.display()
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Client-side fail-closed validation before connecting to a socket path.
///
/// If `socket_path` sits inside [`resolve_runtime_dir`] (directly or in a
/// subdirectory), verifies that the runtime directory and every existing
/// intermediate subdirectory down to `socket_path.parent()` are real
/// directories owned by the current effective user, rejecting group/other
/// permissions (`mode & 0o077 != 0`) on the managed default runtime directory
/// and subdirectories and rejecting group/world-writable permissions
/// (`mode & 0o022 != 0`) on explicit `JCODE_RUNTIME_DIR`/`XDG_RUNTIME_DIR`.
///
/// If the runtime directory or subdirectory does not exist yet (`NotFound`),
/// returns `Ok(())` without creating directories so normal `connect` reports
/// `NotFound`. Custom socket paths outside the runtime directory are allowed.
pub fn validate_runtime_socket_path(socket_path: &Path) -> io::Result<()> {
    let (runtime_root, managed_default) = resolve_runtime_dir_inner();
    validate_runtime_socket_path_for_root_with_mode(socket_path, &runtime_root, managed_default)
}

/// Same as [`validate_runtime_socket_path`] with an explicit runtime root
/// (defaults to strict `0700` managed-default verification).
pub fn validate_runtime_socket_path_for_root(
    socket_path: &Path,
    runtime_root: &Path,
) -> io::Result<()> {
    validate_runtime_socket_path_for_root_with_mode(socket_path, runtime_root, true)
}

fn validate_runtime_socket_path_for_root_with_mode(
    socket_path: &Path,
    runtime_root: &Path,
    #[cfg_attr(not(unix), allow(unused_variables))] managed_default: bool,
) -> io::Result<()> {
    let Some(parent) = socket_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Ok(());
    };
    let Some(relative) = relative_runtime_subpath(parent, runtime_root) else {
        return Ok(());
    };

    #[cfg(unix)]
    {
        validate_existing_runtime_tree_unix_for_uid(
            runtime_root,
            &relative,
            jcode_sys::geteuid(),
            managed_default,
        )
    }
    #[cfg(not(unix))]
    {
        validate_existing_runtime_tree_non_unix(runtime_root, &relative)
    }
}

/// Verify that a Unix domain socket path fits within the platform's
/// `sockaddr_un.sun_path` limit (103 bytes on macOS/BSD, 107 bytes on Linux).
pub fn check_unix_socket_path_len(
    #[cfg_attr(not(unix), allow(unused_variables))] path: &Path,
) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let len = path.as_os_str().as_bytes().len();
        let max_len = jcode_sys::max_unix_socket_path_len();
        if len > max_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Unix socket path {} exceeds the {max_len}-byte platform limit ({len} bytes); \
                     set JCODE_RUNTIME_DIR to a shorter directory",
                    path.display()
                ),
            ));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        Ok(())
    }
}

fn relative_runtime_subpath(dir: &Path, runtime_root: &Path) -> Option<PathBuf> {
    #[cfg(unix)]
    let (dir, runtime_root) = (
        trim_trailing_slashes_unix(dir),
        trim_trailing_slashes_unix(runtime_root),
    );
    match dir.strip_prefix(runtime_root) {
        Ok(rel) => Some(rel.to_path_buf()),
        Err(_) => None,
    }
}

#[cfg(unix)]
fn trim_trailing_slashes_unix(path: &Path) -> &Path {
    use std::os::unix::ffi::OsStrExt;
    let raw = path.as_os_str().as_bytes();
    let mut end = raw.len();
    while end > 1 && raw[end - 1] == b'/' {
        end -= 1;
    }
    Path::new(std::ffi::OsStr::from_bytes(&raw[..end]))
}

#[cfg(unix)]
fn open_dir_nofollow_friendly(path: &Path) -> io::Result<std::fs::File> {
    jcode_sys::open_dir_nofollow(path).map_err(|err| match err.raw_os_error() {
        Some(code) if code == libc_eloop() => io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "runtime directory must not be a symlink: {}",
                path.display()
            ),
        ),
        Some(code) if code == libc_enotdir() => io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "runtime directory path is not a directory: {}",
                path.display()
            ),
        ),
        _ => err,
    })
}

#[cfg(unix)]
fn open_subdir_nofollow_friendly(
    parent_fd: &std::fs::File,
    segment: &std::ffi::OsStr,
    display_path: &Path,
) -> io::Result<std::fs::File> {
    jcode_sys::open_subdir_nofollow(parent_fd, segment).map_err(|err| match err.raw_os_error() {
        Some(code) if code == libc_eloop() => io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "runtime subdirectory must not be a symlink: {}",
                display_path.display()
            ),
        ),
        Some(code) if code == libc_enotdir() => io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "runtime subdirectory path is not a directory: {}",
                display_path.display()
            ),
        ),
        _ => err,
    })
}

#[cfg(unix)]
fn libc_eloop() -> i32 {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        62
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    {
        40
    }
}

#[cfg(unix)]
fn libc_enotdir() -> i32 {
    20
}

#[cfg(unix)]
fn verify_and_harden_dir_fd(
    dir_fd: &std::fs::File,
    display_path: &Path,
    expected_uid: u32,
    policy: ExistingModePolicy,
) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let meta = dir_fd.metadata()?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "runtime directory path is not a directory: {}",
                display_path.display()
            ),
        ));
    }
    if meta.uid() != expected_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "runtime directory {} is owned by uid {}, expected {}",
                display_path.display(),
                meta.uid(),
                expected_uid
            ),
        ));
    }
    let mode = meta.mode() & 0o777;
    if mode != 0o700 {
        match policy {
            ExistingModePolicy::TightenOwned => {
                jcode_sys::fchmod(dir_fd, 0o700)?;
                let verified = dir_fd.metadata()?;
                if (verified.mode() & 0o777) != 0o700 {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "failed to tighten runtime directory permissions to 0700 on {}",
                            display_path.display()
                        ),
                    ));
                }
            }
            ExistingModePolicy::RejectPermissive => {
                if (mode & 0o022) != 0 || (mode & 0o700) != 0o700 {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "explicit runtime directory {} has insecure permissions {:04o}; \
                             set mode 0700 (chmod 0700) or unset JCODE_RUNTIME_DIR/XDG_RUNTIME_DIR",
                            display_path.display(),
                            mode
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn ensure_runtime_dir_unix_for_uid(
    path: &Path,
    expected_uid: u32,
    policy: ExistingModePolicy,
) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "runtime directory path must not be empty",
        ));
    }

    let trimmed = trim_trailing_slashes_unix(path);
    let mut created_now = false;
    match std::fs::symlink_metadata(trimmed) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "runtime directory must not be a symlink: {}",
                        trimmed.display()
                    ),
                ));
            }
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "runtime directory path is not a directory: {}",
                        trimmed.display()
                    ),
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            match builder.create(trimmed) {
                Ok(()) => created_now = true,
                Err(create_err) if create_err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(create_err) => return Err(create_err),
            }
        }
        Err(err) => return Err(err),
    }

    let dir_fd = open_dir_nofollow_friendly(trimmed)?;
    let effective_policy = if created_now {
        // We just created this directory ourselves (possibly under a strict
        // umask); tightening it to 0700 never mutates a pre-existing user dir.
        ExistingModePolicy::TightenOwned
    } else {
        policy
    };
    verify_and_harden_dir_fd(&dir_fd, trimmed, expected_uid, effective_policy)
}

#[cfg(unix)]
pub(crate) fn ensure_runtime_subdir_unix_for_uid(
    runtime_root: &Path,
    relative: &Path,
    expected_uid: u32,
    root_policy: ExistingModePolicy,
) -> io::Result<()> {
    ensure_runtime_dir_unix_for_uid(runtime_root, expected_uid, root_policy)?;
    let trimmed_root = trim_trailing_slashes_unix(runtime_root);
    let mut current_fd = open_dir_nofollow_friendly(trimmed_root)?;
    verify_and_harden_dir_fd(&current_fd, trimmed_root, expected_uid, root_policy)?;

    let mut current_path = trimmed_root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(segment) => {
                current_path.push(segment);
                match jcode_sys::mkdir_subdir(&current_fd, segment, 0o700) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(err),
                }
                let next_fd = open_subdir_nofollow_friendly(&current_fd, segment, &current_path)?;
                verify_and_harden_dir_fd(
                    &next_fd,
                    &current_path,
                    expected_uid,
                    ExistingModePolicy::TightenOwned,
                )?;
                current_fd = next_fd;
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "runtime subdirectory contains disallowed path component: {}",
                        relative.display()
                    ),
                ));
            }
        }
    }

    Ok(())
}

#[cfg(unix)]
pub(crate) fn validate_existing_runtime_tree_unix_for_uid(
    runtime_root: &Path,
    relative: &Path,
    expected_uid: u32,
    managed_default: bool,
) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    if runtime_root.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "runtime directory path must not be empty",
        ));
    }

    let trimmed_root = trim_trailing_slashes_unix(runtime_root);
    let mut current_fd = match open_dir_nofollow_friendly(trimmed_root) {
        Ok(fd) => fd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };

    let check_fd = |fd: &std::fs::File, display: &Path, disallow_mask: u32| -> io::Result<()> {
        let meta = fd.metadata()?;
        if !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "runtime directory path is not a directory: {}",
                    display.display()
                ),
            ));
        }
        if meta.uid() != expected_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to connect inside runtime directory {} owned by uid {}, expected {}",
                    display.display(),
                    meta.uid(),
                    expected_uid
                ),
            ));
        }
        let mode = meta.mode() & 0o777;
        if (mode & disallow_mask) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to connect inside runtime directory {} with insecure permissions {:04o}",
                    display.display(),
                    mode
                ),
            ));
        }
        Ok(())
    };

    let root_disallow_mask = if managed_default { 0o077 } else { 0o022 };
    check_fd(&current_fd, trimmed_root, root_disallow_mask)?;

    let mut current_path = trimmed_root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(segment) => {
                current_path.push(segment);
                let next_fd =
                    match open_subdir_nofollow_friendly(&current_fd, segment, &current_path) {
                        Ok(fd) => fd,
                        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
                        Err(err) => return Err(err),
                    };
                check_fd(&next_fd, &current_path, 0o077)?;
                current_fd = next_fd;
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "runtime socket parent contains disallowed path component: {}",
                        relative.display()
                    ),
                ));
            }
        }
    }

    Ok(())
}

#[cfg(not(unix))]
fn ensure_private_runtime_dir_non_unix(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "runtime directory path must not be empty",
        ));
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "runtime directory must not be a symlink: {}",
                        path.display()
                    ),
                ));
            }
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "runtime directory path is not a directory: {}",
                        path.display()
                    ),
                ));
            }
            #[cfg(windows)]
            super::schedule_windows_path_hardening(path, true);
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir_all(path)?;
            jcode_core::fs::set_directory_permissions_owner_only(path)
        }
        Err(err) => Err(err),
    }
}

#[cfg(not(unix))]
fn validate_existing_runtime_tree_non_unix(runtime_root: &Path, relative: &Path) -> io::Result<()> {
    let check_existing = |path: &Path| -> io::Result<bool> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "runtime directory must not be a symlink: {}",
                            path.display()
                        ),
                    ));
                }
                if !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "runtime directory path is not a directory: {}",
                            path.display()
                        ),
                    ));
                }
                Ok(true)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    };

    if !check_existing(runtime_root)? {
        return Ok(());
    }
    let mut current = runtime_root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(segment) => {
                current.push(segment);
                if !check_existing(&current)? {
                    return Ok(());
                }
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "runtime socket parent contains disallowed path component: {}",
                        relative.display()
                    ),
                ));
            }
        }
    }
    Ok(())
}
