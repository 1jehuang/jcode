//! Purpose: Write export bytes to a new file inside a caller-trusted destination root with atomic create-new semantics.
//! Invariants: The root is chosen by the trusted owner, never by a client; names are one plain component; complete contents appear atomically through link(2), which never replaces an existing entry or follows a planted symlink; partial files are removed.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/destination.rs
//! ├── external: std [runtime]
//! └── external: uuid [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/session_commands/destination.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-app-core/src/session_commands/service_tests.rs
//! └── crates/jcode-app-core/src/session_commands/services.rs

use std::io::Write;
use std::path::{Component, Path, PathBuf};

#[derive(Debug)]
pub enum DestinationError {
    InvalidName,
    Exists,
    /// Raw filesystem diagnostics are deliberately not carried to clients.
    Unavailable,
}

/// One normal path component without controls, separators or a leading dot.
pub fn valid_file_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
}

fn real_directory(root: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(root)?;
    // shortcut: checks only the final root component; ancestor swaps need openat-based policy (track 03).
    if std::fs::symlink_metadata(root)?.is_dir() {
        Ok(())
    } else {
        Err(std::io::Error::other("export root is not a real directory"))
    }
}

pub fn write_create_new(
    root: &Path,
    name: &str,
    contents: &[u8],
) -> Result<PathBuf, DestinationError> {
    if !valid_file_name(name) {
        return Err(DestinationError::InvalidName);
    }
    real_directory(root).map_err(|_| DestinationError::Unavailable)?;
    let destination = root.join(name);
    let partial = root.join(format!(".{name}.{}.partial", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&partial)
        .map_err(|_| DestinationError::Unavailable)?;
    let result = file
        .write_all(contents)
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::hard_link(&partial, &destination));
    drop(file);
    let _ = std::fs::remove_file(&partial);
    match result {
        Ok(()) => Ok(destination),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(DestinationError::Exists)
        }
        Err(_) => Err(DestinationError::Unavailable),
    }
}
