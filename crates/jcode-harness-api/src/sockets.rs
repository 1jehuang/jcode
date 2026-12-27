//! Socket path resolution shared by every harness API client and the bridge.
//!
//! Runtime directory resolution is owned by `jcode-storage` and re-exported
//! here so the daemon, bridge, and every Rust client always resolve the exact
//! same directory and enforce the same `0700` owner-checked invariants.

use std::path::PathBuf;

pub use jcode_storage::{
    check_unix_socket_path_len, ensure_explicit_runtime_dir, ensure_private_runtime_dir,
    ensure_runtime_or_custom_dir, ensure_runtime_or_custom_dir_for_root, ensure_runtime_subdir,
    prepare_runtime_dir, resolve_runtime_dir, runtime_dir, validate_runtime_socket_path,
    validate_runtime_socket_path_for_root,
};

/// Path of the versioned harness API socket. `JCODE_API_SOCKET` overrides it.
pub fn api_socket_path() -> PathBuf {
    if let Some(custom) = jcode_env::var_os("JCODE_API_SOCKET").filter(|value| !value.is_empty()) {
        return PathBuf::from(custom);
    }
    runtime_dir().join("jcode-api.sock")
}

/// Path of the internal daemon socket the bridge translates onto.
/// `JCODE_SOCKET` overrides it.
pub fn legacy_socket_path() -> PathBuf {
    if let Some(custom) = jcode_env::var_os("JCODE_SOCKET").filter(|value| !value.is_empty()) {
        return PathBuf::from(custom);
    }
    runtime_dir().join("jcode.sock")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serialize env-mutating tests in this module.
    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The two sockets must always be siblings. A client that resolves one
    /// directory while the bridge resolves another cannot connect at all,
    /// which is exactly the bug this module exists to prevent.
    #[test]
    fn the_api_socket_sits_beside_the_daemon_socket() {
        let _lock = env_lock();
        let api = resolve_runtime_dir().join("jcode-api.sock");
        let legacy = resolve_runtime_dir().join("jcode.sock");
        assert_eq!(api.parent(), legacy.parent());
    }

    #[test]
    fn socket_names_are_stable() {
        let _lock = env_lock();
        assert_eq!(
            resolve_runtime_dir()
                .join("jcode-api.sock")
                .file_name()
                .unwrap(),
            "jcode-api.sock"
        );
    }

    #[test]
    fn runtime_dir_matches_jcode_storage_for_all_overrides() {
        let _lock = env_lock();
        let explicit = PathBuf::from("/jcode-test-explicit-runtime");
        let xdg = PathBuf::from("/jcode-test-xdg-runtime");

        {
            let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &explicit);
            let _xdg = jcode_env::EnvVarGuard::set("XDG_RUNTIME_DIR", &xdg);
            let _api = jcode_env::EnvVarGuard::remove("JCODE_API_SOCKET");
            let _sock = jcode_env::EnvVarGuard::remove("JCODE_SOCKET");
            assert_eq!(runtime_dir(), jcode_storage::runtime_dir());
            assert_eq!(runtime_dir(), explicit);
            assert_eq!(api_socket_path(), explicit.join("jcode-api.sock"));
            assert_eq!(legacy_socket_path(), explicit.join("jcode.sock"));
        }

        {
            let _rt = jcode_env::EnvVarGuard::remove("JCODE_RUNTIME_DIR");
            let _xdg = jcode_env::EnvVarGuard::set("XDG_RUNTIME_DIR", &xdg);
            assert_eq!(runtime_dir(), jcode_storage::runtime_dir());
            assert_eq!(runtime_dir(), xdg);
        }

        {
            let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", "");
            let _xdg = jcode_env::EnvVarGuard::set("XDG_RUNTIME_DIR", &xdg);
            assert_eq!(resolve_runtime_dir(), xdg);
            assert_eq!(resolve_runtime_dir(), jcode_storage::resolve_runtime_dir());
        }

        {
            let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &explicit);
            let _api = jcode_env::EnvVarGuard::set("JCODE_API_SOCKET", "");
            let _sock = jcode_env::EnvVarGuard::set("JCODE_SOCKET", "");
            assert_eq!(api_socket_path(), explicit.join("jcode-api.sock"));
            assert_eq!(legacy_socket_path(), explicit.join("jcode.sock"));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_runtime_dir_ignores_tmpdir_and_matches_storage() {
        let _lock = env_lock();
        let _rt = jcode_env::EnvVarGuard::remove("JCODE_RUNTIME_DIR");
        let _xdg = jcode_env::EnvVarGuard::remove("XDG_RUNTIME_DIR");
        let _uid = jcode_env::EnvVarGuard::remove("UID");

        let api_tmp = {
            let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", "/tmp");
            resolve_runtime_dir()
        };
        let api_var_tmp = {
            let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", "/var/tmp");
            resolve_runtime_dir()
        };
        assert_eq!(
            api_tmp,
            api_var_tmp,
            "jcode-harness-api runtime_dir must ignore TMPDIR (got {} vs {})",
            api_tmp.display(),
            api_var_tmp.display()
        );
        assert_eq!(api_tmp, jcode_storage::resolve_runtime_dir());
        assert_eq!(api_tmp.file_name().and_then(|s| s.to_str()), Some("jcode"));
    }
}
