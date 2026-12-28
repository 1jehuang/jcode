//! Never remove or replace lock files: all contenders need the same inode.
use super::{Path, Result, storage};
use std::fs::{File, TryLockError};

fn open_lock(dir: &Path, name: &str) -> std::io::Result<File> {
    std::fs::create_dir_all(dir)?;
    File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(name))
}

/// Only serializes short read-modify-write operations. Never held over HTTP.
pub(super) fn state_lock() -> Result<File> {
    let file = open_lock(&storage::jcode_dir()?, "mobile_sync.lock")?;
    file.lock()?;
    Ok(file)
}

/// An independent, nonblocking election for periodic work only.
pub(super) fn try_background_lock(home: &Path) -> Result<Option<File>> {
    try_lock(home, "mobile_sync.background.lock")
}

/// Layout-only companions must not displace transcript reconciliation.
#[cfg(target_os = "linux")]
pub(super) fn try_layout_lock(home: &Path) -> Result<Option<File>> {
    try_lock(home, "mobile_sync.layout.lock")
}

fn try_lock(home: &Path, name: &str) -> Result<Option<File>> {
    let file = open_lock(home, name)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}
