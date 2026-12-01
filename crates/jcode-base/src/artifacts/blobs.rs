//! Purpose: Finalize bounded content addressed blobs before atomic metadata replacement.
//! Invariants: Regular files, byte limits and SHA256 digests are verified without following leaf symlinks on Unix.
//! Outbound module/file tree:
//! crates/jcode-base/src/artifacts/blobs.rs
//! ├── crates/jcode-base/src/artifacts/schema.rs
//! ├── external: anyhow [runtime]
//! ├── external: libc [runtime]
//! ├── external: std [runtime]
//! └── external: tempfile [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/artifacts/blobs.rs
//! ├── crates/jcode-base/src/artifacts/migration.rs
//! ├── crates/jcode-base/src/artifacts/mod.rs
//! ├── crates/jcode-base/src/artifacts/recovery.rs
//! ├── crates/jcode-base/src/artifacts/repository.rs
//! └── crates/jcode-base/src/artifacts/transfer.rs
use super::schema::*;
use anyhow::{Result, bail};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
};

pub(crate) fn directory(path: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.is_dir() || meta.file_type().is_symlink() {
            bail!("unsafe directory");
        }
    } else {
        fs::create_dir_all(path)?;
    }
    Ok(())
}
pub(crate) fn open_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        bail!("expected regular file");
    }
    Ok(file)
}
pub(crate) fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = open_file(path)?;
    if file.metadata()?.len() > limit {
        bail!("file exceeds limit");
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("file grew beyond limit");
    }
    Ok(bytes)
}
pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing parent"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    sync_directory(parent)?;
    Ok(())
}
pub(crate) fn put(root: &Path, bytes: &[u8], mime: &str) -> Result<BlobRef> {
    valid_mime(mime)?;
    if bytes.len() > MAX_BLOB_BYTES {
        bail!("blob exceeds limit");
    }
    let reference = BlobRef {
        digest: digest(bytes),
        bytes: bytes.len() as u64,
        mime: mime.into(),
    };
    let path = root.join(&reference.digest);
    if path.symlink_metadata().is_ok() {
        verify(root, &reference)?;
    } else {
        let mut temp = tempfile::NamedTempFile::new_in(root)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        match temp.persist_noclobber(&path) {
            Ok(_) => sync_directory(root)?,
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                verify(root, &reference)?;
            }
            Err(e) => return Err(e.error.into()),
        }
    }
    Ok(reference)
}
pub(crate) fn verify(root: &Path, reference: &BlobRef) -> Result<Vec<u8>> {
    reference.validate()?;
    let bytes = read(&root.join(&reference.digest), MAX_BLOB_BYTES as u64)?;
    if bytes.len() as u64 != reference.bytes || digest(&bytes) != reference.digest {
        bail!("blob digest/size mismatch");
    }
    Ok(bytes)
}
