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
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
#[cfg(any(test, feature = "test-support"))]
use std::time::{Duration, Instant};

#[cfg(any(test, feature = "test-support"))]
const DEFAULT_TEST_ENV_LOCK_TIMEOUT_SECS: u64 = 300;
#[cfg(any(test, feature = "test-support"))]
const TEST_ENV_LOCK_WARN_AFTER: Duration = Duration::from_secs(10);
#[cfg(any(test, feature = "test-support"))]
const TEST_ENV_LOCK_REENTRANT_GRACE: Duration = Duration::from_millis(200);
#[cfg(any(test, feature = "test-support"))]
const TEST_ENV_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(10);

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone)]
struct TestEnvLockHolder {
    id: std::thread::ThreadId,
    name: String,
}

#[cfg(any(test, feature = "test-support"))]
static ENV_LOCK_HOLDER: Mutex<Option<TestEnvLockHolder>> = Mutex::new(None);

#[cfg(any(test, feature = "test-support"))]
pub fn test_env_lock() -> &'static Mutex<()> {
    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    ENV_LOCK.get_or_init(|| Mutex::new(()))
}

#[cfg(any(test, feature = "test-support"))]
pub fn lock_test_env() -> MutexGuard<'static, ()> {
    let mutex = test_env_lock();
    match mutex.try_lock() {
        Ok(guard) => {
            record_test_env_lock_holder();
            guard
        }
        Err(TryLockError::Poisoned(poisoned)) => {
            record_test_env_lock_holder();
            poisoned.into_inner()
        }
        Err(TryLockError::WouldBlock) => wait_for_test_env_lock(mutex, test_env_lock_timeout()),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn try_lock_test_env() -> Option<MutexGuard<'static, ()>> {
    match test_env_lock().try_lock() {
        Ok(guard) => {
            record_test_env_lock_holder();
            Some(guard)
        }
        Err(TryLockError::Poisoned(poisoned)) => {
            record_test_env_lock_holder();
            Some(poisoned.into_inner())
        }
        Err(TryLockError::WouldBlock) => None,
    }
}

#[cfg(any(test, feature = "test-support"))]
fn test_env_lock_timeout() -> Duration {
    test_env_lock_timeout_from(
        std::env::var("JCODE_TEST_ENV_LOCK_TIMEOUT_SECS")
            .ok()
            .as_deref(),
    )
}

#[cfg(any(test, feature = "test-support"))]
fn test_env_lock_timeout_from(value: Option<&str>) -> Duration {
    value
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_TEST_ENV_LOCK_TIMEOUT_SECS))
}

#[cfg(any(test, feature = "test-support"))]
fn record_test_env_lock_holder() {
    let current = std::thread::current();
    let holder = TestEnvLockHolder {
        id: current.id(),
        name: current.name().unwrap_or("<unnamed>").to_string(),
    };
    *ENV_LOCK_HOLDER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(holder);
}

#[cfg(any(test, feature = "test-support"))]
fn test_env_lock_holder() -> Option<TestEnvLockHolder> {
    ENV_LOCK_HOLDER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[cfg(any(test, feature = "test-support"))]
fn describe_test_env_lock_holder(holder: Option<&TestEnvLockHolder>) -> String {
    holder
        .map(|holder| format!("{} ({:?})", holder.name, holder.id))
        .unwrap_or_else(|| "<unknown>".to_string())
}

#[cfg(any(test, feature = "test-support"))]
fn wait_for_test_env_lock(mutex: &'static Mutex<()>, timeout: Duration) -> MutexGuard<'static, ()> {
    let started = Instant::now();
    let current = std::thread::current();
    let current_id = current.id();
    let current_name = current.name().unwrap_or("<unnamed>").to_string();
    let mut warned = false;
    let mut reentrant_since = None;
    loop {
        match mutex.try_lock() {
            Ok(guard) => {
                record_test_env_lock_holder();
                return guard;
            }
            Err(TryLockError::Poisoned(poisoned)) => {
                record_test_env_lock_holder();
                return poisoned.into_inner();
            }
            Err(TryLockError::WouldBlock) => {}
        }

        let holder = test_env_lock_holder();
        if holder
            .as_ref()
            .is_some_and(|holder| holder.id == current_id)
        {
            let since = *reentrant_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= TEST_ENV_LOCK_REENTRANT_GRACE {
                panic!(
                    "Re-entrant test-env lock acquisition detected in thread {current_name} ({current_id:?}); \
                     last successful acquirer: {}. Release the outer guard before acquiring again.",
                    describe_test_env_lock_holder(holder.as_ref())
                );
            }
        } else {
            reentrant_since = None;
        }

        let elapsed = started.elapsed();
        if elapsed >= timeout {
            panic!(
                "Timed out after {:.1}s waiting for the shared test-env lock in thread {current_name} ({current_id:?}); \
                 last successful acquirer: {}. Set JCODE_TEST_ENV_LOCK_TIMEOUT_SECS to change this bound.",
                timeout.as_secs_f64(),
                describe_test_env_lock_holder(holder.as_ref())
            );
        }
        if !warned && elapsed >= TEST_ENV_LOCK_WARN_AFTER {
            warned = true;
            eprintln!(
                "warning: test-env lock still held after {:.1}s; thread {current_name} ({current_id:?}) is waiting; \
                 last successful acquirer: {}",
                elapsed.as_secs_f64(),
                describe_test_env_lock_holder(holder.as_ref())
            );
        }
        std::thread::sleep(TEST_ENV_LOCK_POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests;
