#![cfg_attr(test, allow(clippy::items_after_test_module))]

pub use jcode_storage::*;

use anyhow::Result;
use serde::de::DeserializeOwned;
use std::path::Path;

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    jcode_storage::read_json_with_recovery_handler(path, |event| match event {
        jcode_storage::StorageRecoveryEvent::CorruptPrimary { path, error } => {
            crate::logging::warn(&format!(
                "Corrupt JSON at {}, trying backup: {}",
                path.display(),
                error
            ));
        }
        jcode_storage::StorageRecoveryEvent::RecoveredFromBackup { backup_path } => {
            crate::logging::info(&format!("Recovered from backup: {}", backup_path.display()));
        }
    })
}

#[cfg(any(test, feature = "test-support"))]
use std::sync::{Mutex, MutexGuard, OnceLock};

#[cfg(any(test, feature = "test-support"))]
pub fn test_env_lock() -> &'static Mutex<()> {
    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    ENV_LOCK.get_or_init(|| Mutex::new(()))
}

#[cfg(any(test, feature = "test-support"))]
pub fn lock_test_env() -> MutexGuard<'static, ()> {
    test_env_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A private (0700) runtime dir for one test, pointed to by
/// `JCODE_RUNTIME_DIR` until dropped. Hold `lock_test_env()` first: it mutates
/// the process environment. Every test that reaches `runtime_dir()` for
/// anything but resolving a path must use this, so none writes into the real
/// runtime dir.
#[cfg(any(test, feature = "test-support"))]
pub struct TestRuntimeDir {
    // Field order: restore the variable before the directory goes away.
    _env: jcode_env::EnvVarGuard,
    dir: tempfile::TempDir,
}

#[cfg(any(test, feature = "test-support"))]
impl TestRuntimeDir {
    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn test_runtime_dir() -> TestRuntimeDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("test runtime dir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
        .expect("chmod test runtime dir");
    let _env = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", dir.path());
    TestRuntimeDir { _env, dir }
}

#[cfg(test)]
mod tests;
