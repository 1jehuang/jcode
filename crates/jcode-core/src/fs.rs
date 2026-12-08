use std::path::Path;

#[cfg(all(test, windows))]
#[path = "fs_windows_tests.rs"]
mod windows_tests;

/// Set file permissions to owner-only read/write (0o600).
/// On Windows, replaces the DACL with a protected full-control ACE for the
/// current process user so inherited or explicit access for other principals
/// cannot expose secret-bearing files.
pub fn set_permissions_owner_only(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(path, perms)
    }
    #[cfg(windows)]
    {
        set_windows_acl_owner_only(path, 0)
    }
}

/// Set directory permissions to owner-only read/write/execute (0o700).
/// New Windows child objects inherit the same current-user-only access rule.
/// Existing descendants are not modified. Secret files must be hardened
/// individually, including legacy files discovered during read-time repair.
pub fn set_directory_permissions_owner_only(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(path, perms)
    }
    #[cfg(windows)]
    {
        use jcode_sys::windows::SUB_CONTAINERS_AND_OBJECTS_INHERIT;
        set_windows_acl_owner_only(path, SUB_CONTAINERS_AND_OBJECTS_INHERIT)
    }
}

#[cfg(windows)]
fn set_windows_acl_owner_only(
    path: &Path,
    inheritance: jcode_sys::windows::ACE_FLAGS,
) -> std::io::Result<()> {
    jcode_sys::windows::set_owner_only_acl(path, inheritance)
}
