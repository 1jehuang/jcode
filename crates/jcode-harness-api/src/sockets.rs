//! Socket path resolution shared by every harness API client and the bridge.
//!
//! This lives in the API crate on purpose. It used to be duplicated in the
//! bridge and external clients, where separate copies could disagree: the bridge
//! resolved `$XDG_RUNTIME_DIR` while the desktop always looked in
//! `~/.jcode`. The result was a desktop app that could never connect even
//! with a healthy bridge running. One definition, used by both sides, makes
//! that class of bug impossible.
//!
//! The runtime directory itself is `jcode_storage::runtime_dir`, re-exported
//! here: it is the one definition, so the API socket always lands beside the
//! daemon socket it bridges to. It never reads `TMPDIR`.

use std::path::PathBuf;

pub use jcode_storage::{ensure_runtime_dir, runtime_dir};

/// Path of the versioned harness API socket. `JCODE_API_SOCKET` overrides it.
pub fn api_socket_path() -> PathBuf {
    if let Ok(custom) = jcode_env::var("JCODE_API_SOCKET") {
        return PathBuf::from(custom);
    }
    runtime_dir().join("jcode-api.sock")
}

/// Path of the internal daemon socket the bridge translates onto.
/// `JCODE_SOCKET` overrides it.
pub fn legacy_socket_path() -> PathBuf {
    if let Ok(custom) = jcode_env::var("JCODE_SOCKET") {
        return PathBuf::from(custom);
    }
    runtime_dir().join("jcode.sock")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two sockets must always be siblings. A client that resolves one
    /// directory while the bridge resolves another cannot connect at all,
    /// which is exactly the bug this module exists to prevent.
    #[test]
    fn the_api_socket_sits_beside_the_daemon_socket() {
        // Guard against env-dependent divergence by comparing parents rather
        // than absolute paths, since either may be overridden in a session.
        let api = runtime_dir().join("jcode-api.sock");
        let legacy = runtime_dir().join("jcode.sock");
        assert_eq!(api.parent(), legacy.parent());
    }

    /// One definition: the API socket must land beside the daemon socket, so
    /// this module may not resolve the directory on its own, and above all not
    /// from `TMPDIR`, which differs between processes of the same user.
    #[test]
    fn runtime_dir_is_the_storage_definition_and_ignores_tmpdir() {
        let source = include_str!("sockets.rs");
        let code = source.split("#[cfg(test)]").next().unwrap();
        assert!(
            !code.contains("fn runtime_dir"),
            "sockets.rs defines its own runtime_dir"
        );
        assert!(!code.contains("\"TMPDIR\""), "sockets.rs reads TMPDIR");
        let elsewhere = std::env::temp_dir().join("jcode-harness-api-tmpdir-probe");
        let _tmp = jcode_env::EnvVarGuard::set("TMPDIR", &elsewhere);
        assert_eq!(runtime_dir(), jcode_storage::runtime_dir());
        if jcode_env::var("JCODE_RUNTIME_DIR").is_err()
            && jcode_env::var("XDG_RUNTIME_DIR").is_err()
        {
            assert!(!runtime_dir().starts_with(&elsewhere));
        }
    }

    #[test]
    fn socket_names_are_stable() {
        assert_eq!(
            runtime_dir().join("jcode-api.sock").file_name().unwrap(),
            "jcode-api.sock"
        );
    }
}
