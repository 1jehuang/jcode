//! Hosted Unix scoped I/O. Trust the service-configured base, not its children.
use super::TenantStore;
use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

impl TenantStore {
    /// `path` has already passed `resolve`. Pin each directory and check the
    /// opened leaf before reading or truncating, never reopen it by pathname.
    pub(super) fn open_hosted(&self, path: &Path, write: bool) -> io::Result<File> {
        let invalid = || io::Error::new(ErrorKind::InvalidInput, "invalid hosted store path");
        let base = self
            .root
            .parent()
            .and_then(Path::parent)
            .ok_or_else(invalid)?;
        let relative = path.strip_prefix(base).map_err(|_| invalid())?;
        let leaf = relative.file_name().ok_or_else(invalid)?;
        let base = if base.as_os_str().is_empty() {
            Path::new(".")
        } else {
            base
        };
        if write {
            std::fs::create_dir_all(base)?;
        }
        let flags = OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let directory = flags | OFlags::DIRECTORY | OFlags::RDONLY;
        let mut dir = open(base, directory, Mode::empty())?;
        for part in relative.parent().ok_or_else(invalid)?.components() {
            let Component::Normal(name) = part else {
                return Err(invalid());
            };
            if write
                && let Err(err) = mkdirat(&dir, name, Mode::RWXU)
                && err != rustix::io::Errno::EXIST
            {
                return Err(err.into());
            }
            dir = openat(&dir, name, directory, Mode::empty())?;
        }
        let access = if write {
            OFlags::WRONLY | OFlags::CREATE
        } else {
            OFlags::RDONLY
        };
        let fd = openat(
            &dir,
            leaf,
            flags | access | OFlags::NONBLOCK,
            Mode::RUSR | Mode::WUSR,
        )?;
        let file = File::from(fd);
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "expected private regular file",
            ));
        }
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TenantId;
    use std::os::unix::fs::symlink;

    #[test]
    fn scoped_io_refuses_linked_tenant_directory_ancestor_and_leaf() {
        let root = tempfile::tempdir().unwrap();
        let store =
            |id| TenantStore::for_tenant(root.path(), TenantId::remote(id).unwrap()).unwrap();
        let a = store("a");
        let b = store("b");
        let rel = "sessions/shared.json";
        let original = b.write_scoped(rel, b"private").unwrap();
        let deny = || {
            assert!(a.read_scoped(rel).is_err());
            assert!(a.write_scoped(rel, b"overwrite").is_err());
            assert_eq!(std::fs::read(&original).unwrap(), b"private");
        };
        symlink(b.root(), a.root()).unwrap();
        deny();
        std::fs::remove_file(a.root()).unwrap();
        std::fs::create_dir(a.root()).unwrap();
        symlink(b.sessions_dir(), a.sessions_dir()).unwrap();
        deny();
        std::fs::remove_file(a.sessions_dir()).unwrap();
        std::fs::create_dir(a.sessions_dir()).unwrap();
        let leaf = a.resolve(rel).unwrap();
        symlink(&original, &leaf).unwrap();
        deny();
        std::fs::remove_file(&leaf).unwrap();
        std::fs::hard_link(&original, &leaf).unwrap();
        deny();
    }
}
