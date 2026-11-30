//! Purpose: validate and stage user-selected import files without applying them.
//! Outbound tree: [`crate::staging`] -> filesystem reads only; no session, policy,
//! directory-trust, process, network, or destination mutation.
//! Inbound consumers: import preview/apply adapters can consume [`ImportPlan`]
//! and must perform their own authorization before any write or activation.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Maximum size of one imported file admitted to a preview plan.
pub const MAX_STAGED_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedFile {
    relative_path: PathBuf,
    source_digest: String,
    destination_digest: Option<String>,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPlan {
    source_root: PathBuf,
    destination_root: PathBuf,
    files: Vec<StagedFile>,
}

impl StagedFile {
    pub fn relative_path(&self) -> &Path {
        &self.relative_path
    }
    pub fn source_digest(&self) -> &str {
        &self.source_digest
    }
    pub fn destination_digest(&self) -> Option<&str> {
        self.destination_digest.as_deref()
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl ImportPlan {
    pub fn source_root(&self) -> &Path {
        &self.source_root
    }
    pub fn destination_root(&self) -> &Path {
        &self.destination_root
    }
    pub fn files(&self) -> &[StagedFile] {
        &self.files
    }

    /// Detect stale inputs before an adapter requests approval. This is a read-only
    /// check, not an authorization receipt or a race-free filesystem write lease.
    pub fn validate_unchanged(&self) -> Result<(), StageError> {
        let current = stage_import(
            &self.source_root,
            &self.destination_root,
            self.files.iter().map(|file| file.relative_path.clone()),
        )?;
        for (expected, actual) in self.files.iter().zip(current.files.iter()) {
            if expected != actual {
                return Err(StageError::SourceChanged {
                    path: expected.relative_path.clone(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageError {
    InvalidRelativePath(PathBuf),
    Symlink(PathBuf),
    TooManyFiles,
    MissingSource(PathBuf),
    SourceTooLarge { path: PathBuf, bytes: u64 },
    SourceChanged { path: PathBuf },
    Io { path: PathBuf, message: String },
}

impl std::fmt::Display for StageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRelativePath(path) => write!(f, "invalid import path: {}", path.display()),
            Self::Symlink(path) => write!(f, "import path contains a symlink: {}", path.display()),
            Self::TooManyFiles => write!(f, "import preview exceeds 64 files"),
            Self::MissingSource(path) => {
                write!(f, "import source is not a file: {}", path.display())
            }
            Self::SourceTooLarge { path, bytes } => write!(
                f,
                "import source exceeds {} bytes: {} ({bytes})",
                MAX_STAGED_FILE_BYTES,
                path.display()
            ),
            Self::SourceChanged { path } => {
                write!(f, "import source changed while staging: {}", path.display())
            }
            Self::Io { path, message } => write!(f, "cannot stage {}: {message}", path.display()),
        }
    }
}

impl std::error::Error for StageError {}

fn validate_relative_path(path: &Path) -> Result<(), StageError> {
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || !path.components().any(|c| matches!(c, Component::Normal(_)))
    {
        return Err(StageError::InvalidRelativePath(path.to_path_buf()));
    }
    if path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(StageError::InvalidRelativePath(path.to_path_buf()));
    }
    Ok(())
}

// Reject static symlinks in every path component, including the selected root's
// ancestors. Concurrent filesystem replacement still requires a host-owned lease
// at apply time. This staging API cannot grant such authority.
fn reject_symlinks(path: &Path) -> Result<(), StageError> {
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component.as_os_str());
        match std::fs::symlink_metadata(&prefix) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(StageError::Symlink(prefix));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(StageError::Io {
                    path: prefix,
                    message: error.to_string(),
                });
            }
        }
    }
    Ok(())
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, StageError> {
    reject_symlinks(path)?;
    let file = std::fs::File::open(path).map_err(|error| StageError::Io {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    if !file
        .metadata()
        .map_err(|error| StageError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?
        .is_file()
    {
        return Err(StageError::MissingSource(path.to_path_buf()));
    }
    let mut bytes = Vec::new();
    file.take(MAX_STAGED_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| StageError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
    if bytes.len() as u64 > MAX_STAGED_FILE_BYTES {
        return Err(StageError::SourceTooLarge {
            path: path.to_path_buf(),
            bytes: bytes.len() as u64,
        });
    }
    Ok(bytes)
}

fn digest(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("sha256:{:x}", hasher.finalize())
}

/// Read and validate an explicit file list for preview. This function never writes,
/// creates directories, or grants trust. Bytes remain untrusted and inert.
pub fn stage_import<I, P>(
    source_root: &Path,
    destination_root: &Path,
    paths: I,
) -> Result<ImportPlan, StageError>
where
    I: IntoIterator<Item = P>,
    P: Into<PathBuf>,
{
    let mut files = Vec::new();
    for relative_path in paths.into_iter().map(Into::into) {
        if files.len() == 64 {
            return Err(StageError::TooManyFiles);
        }
        validate_relative_path(&relative_path)?;
        if files
            .iter()
            .any(|file: &StagedFile| file.relative_path == relative_path)
        {
            return Err(StageError::InvalidRelativePath(relative_path));
        }
        let source = source_root.join(&relative_path);
        reject_symlinks(&source)?;
        let metadata = std::fs::metadata(&source).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                StageError::MissingSource(source.clone())
            } else {
                StageError::Io {
                    path: source.clone(),
                    message: error.to_string(),
                }
            }
        })?;
        if !metadata.is_file() {
            return Err(StageError::MissingSource(source));
        }
        if metadata.len() > MAX_STAGED_FILE_BYTES {
            return Err(StageError::SourceTooLarge {
                path: source,
                bytes: metadata.len(),
            });
        }
        let bytes = read_bounded(&source)?;
        if bytes.len() as u64 != metadata.len() {
            return Err(StageError::SourceChanged { path: source });
        }
        let destination = destination_root.join(&relative_path);
        reject_symlinks(&destination)?;
        let destination_digest = match std::fs::symlink_metadata(&destination) {
            Ok(_) => Some(digest(&read_bounded(&destination)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(StageError::Io {
                    path: destination,
                    message: error.to_string(),
                });
            }
        };
        files.push(StagedFile {
            relative_path,
            source_digest: digest(&bytes),
            destination_digest,
            bytes,
        });
    }
    Ok(ImportPlan {
        source_root: source_root.to_path_buf(),
        destination_root: destination_root.to_path_buf(),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        std::env::temp_dir().canonicalize().unwrap().join(format!(
            "jcode-import-{label}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn stages_bytes_and_destination_hash_without_mutation() {
        let root = temp_dir("stage");
        let source = root.join("source");
        let destination = root.join("destination");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(source.join("AGENTS.md"), b"safe guidance").unwrap();
        std::fs::write(destination.join("AGENTS.md"), b"old guidance").unwrap();
        let plan = stage_import(&source, &destination, [PathBuf::from("AGENTS.md")]).unwrap();
        assert_eq!(plan.files[0].bytes, b"safe guidance");
        assert_ne!(
            plan.files[0].source_digest,
            plan.files[0].destination_digest.clone().unwrap()
        );
        assert_eq!(
            std::fs::read(destination.join("AGENTS.md")).unwrap(),
            b"old guidance"
        );
        plan.validate_unchanged().unwrap();
        std::fs::write(destination.join("AGENTS.md"), b"user edits").unwrap();
        assert!(matches!(
            plan.validate_unchanged(),
            Err(StageError::SourceChanged { .. })
        ));
        assert_eq!(plan.files()[0].bytes(), b"safe guidance");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_traversal_and_oversized_sources() {
        let root = temp_dir("reject");
        std::fs::create_dir_all(&root).unwrap();
        assert!(matches!(
            stage_import(&root, &root, [PathBuf::from("../secret")]),
            Err(StageError::InvalidRelativePath(_))
        ));
        std::fs::write(
            root.join("large"),
            vec![0u8; (MAX_STAGED_FILE_BYTES + 1) as usize],
        )
        .unwrap();
        assert!(matches!(
            stage_import(&root, &root, [PathBuf::from("large")]),
            Err(StageError::SourceTooLarge { .. })
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_source_and_destination_symlinks() {
        let root = temp_dir("symlink");
        std::fs::create_dir_all(root.join("source")).unwrap();
        std::fs::create_dir_all(root.join("destination")).unwrap();
        std::fs::write(root.join("outside"), b"private").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), root.join("source/AGENTS.md")).unwrap();
        assert!(matches!(
            stage_import(
                &root.join("source"),
                &root.join("destination"),
                [PathBuf::from("AGENTS.md")]
            ),
            Err(StageError::Symlink(_))
        ));
        std::fs::remove_file(root.join("source/AGENTS.md")).unwrap();
        std::fs::write(root.join("source/AGENTS.md"), b"guidance").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), root.join("destination/AGENTS.md"))
            .unwrap();
        assert!(matches!(
            stage_import(
                &root.join("source"),
                &root.join("destination"),
                [PathBuf::from("AGENTS.md")]
            ),
            Err(StageError::Symlink(_))
        ));
        assert_eq!(std::fs::read(root.join("outside")).unwrap(), b"private");
        std::fs::remove_dir_all(root).unwrap();
    }
}
