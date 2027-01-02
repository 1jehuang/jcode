//! Hosted Unix scoped I/O. Trust the service-configured base, not its children.
use super::TenantStore;
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, renameat, unlinkat};
use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

fn open_leaf(
    flags: OFlags,
    mut open: impl FnMut(OFlags, Mode) -> rustix::io::Result<OwnedFd>,
) -> io::Result<File> {
    let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut attempt = || open(flags, Mode::RUSR | Mode::WUSR);
    // On macOS, racing to create the first leaf can return ENOENT. Repeat
    // only that openat on the pinned parent, keeping even O_EXCL intact.
    let fd = match attempt() {
        Err(rustix::io::Errno::NOENT) if flags.contains(OFlags::CREATE) => attempt()?,
        result => result?,
    };
    Ok(File::from(fd))
}

fn private_leaf(snapshot: bool, mut open: impl FnMut() -> io::Result<File>) -> io::Result<File> {
    let mut file = open()?;
    let mut metadata = file.metadata()?;
    // A draining executor can publish its next checkpoint or inbox receipt
    // between openat and fstat. Discard the now-unlinked snapshot. Reopen
    // once on the same pinned directory, never retry a write or lock open.
    if snapshot && metadata.is_file() && metadata.nlink() == 0 {
        file = open()?;
        metadata = file.metadata()?;
    }
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "expected private regular file",
        ));
    }
    Ok(file)
}

impl TenantStore {
    /// `path` has already passed `resolve`. Pin each directory and check the
    /// opened leaf before reading or truncating, never reopen it by pathname.
    fn pinned_parent<'a>(&self, path: &'a Path, write: bool) -> io::Result<(File, &'a OsStr)> {
        let invalid = || io::Error::new(ErrorKind::InvalidInput, "invalid hosted store path");
        if path == self.root {
            return Err(invalid());
        }
        let leaf = path.file_name().ok_or_else(invalid)?;
        let dir = self.pinned_directory(path.parent().ok_or_else(invalid)?, write)?;
        Ok((dir, leaf))
    }

    pub(crate) fn open_sessions_dir(&self) -> io::Result<File> {
        self.pinned_directory(&self.sessions_dir(), false)
    }

    pub(crate) fn pinned_directory(&self, path: &Path, write: bool) -> io::Result<File> {
        let invalid = || io::Error::new(ErrorKind::InvalidInput, "invalid hosted directory");
        if !path.starts_with(&self.root) {
            return Err(invalid());
        }
        let base = self
            .root
            .parent()
            .and_then(Path::parent)
            .ok_or_else(invalid)?;
        let relative = path.strip_prefix(base).map_err(|_| invalid())?;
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
        for part in relative.components() {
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
        Ok(File::from(dir))
    }

    pub(super) fn open_hosted(&self, path: &Path, write: bool) -> io::Result<File> {
        let (dir, leaf) = self.pinned_parent(path, write)?;
        let access = if write {
            OFlags::RDWR | OFlags::CREATE
        } else {
            OFlags::RDONLY
        };
        let snapshot = !write && path.extension() == Some(OsStr::new("json"));
        private_leaf(snapshot, || {
            open_leaf(access | OFlags::NONBLOCK, |flags, mode| {
                openat(&dir, leaf, flags, mode)
            })
        })
    }

    pub(super) fn unlink_hosted(&self, path: &Path) -> io::Result<()> {
        let (dir, leaf) = self.pinned_parent(path, false)?;
        unlinkat(&dir, leaf, AtFlags::empty())?;
        dir.sync_all()
    }

    pub(super) fn replace_hosted(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let (dir, leaf) = self.pinned_parent(path, true)?;
        let tmp = format!(".snapshot-{}", uuid::Uuid::new_v4());
        let mut file = open_leaf(
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            |flags, mode| openat(&dir, tmp.as_str(), flags, mode),
        )?;
        let result = (|| -> io::Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            renameat(&dir, tmp.as_str(), &dir, leaf)?;
            Ok(())
        })();
        if let Err(write) = result {
            if let Err(cleanup) = unlinkat(&dir, tmp.as_str(), AtFlags::empty()) {
                return Err(io::Error::new(
                    write.kind(),
                    format!("snapshot failed: {write}; cleanup failed: {cleanup}"),
                ));
            }
            return Err(write);
        }
        dir.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TenantId;
    use rustix::io::Errno;
    use std::os::unix::fs::symlink;

    #[test]
    fn snapshot_reopens_once_only_when_publication_unlinked_the_reader() -> io::Result<()> {
        use std::io::Read;
        let root = tempfile::tempdir()?;
        let path = root.path().join("receipt.json");
        let next = root.path().join("next");
        std::fs::write(&path, "old")?;
        let mut attempts = 0;
        let mut current = private_leaf(true, || {
            let file = File::open(&path)?;
            attempts += 1;
            if attempts == 1 {
                std::fs::write(&next, "new")?;
                std::fs::rename(&next, &path)?;
            }
            Ok(file)
        })?;
        let mut value = String::new();
        current.read_to_string(&mut value)?;
        assert_eq!((attempts, value.as_str()), (2, "new"));
        for (snapshot, expected) in [(true, 2), (false, 1)] {
            let mut attempts = 0;
            let error = private_leaf(snapshot, || {
                attempts += 1;
                std::fs::write(&path, "pending")?;
                let file = File::open(&path)?;
                std::fs::remove_file(&path)?;
                Ok(file)
            })
            .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData);
            assert_eq!(attempts, expected);
        }
        Ok(())
    }

    #[test]
    fn leaf_create_retries_transient_enoent_without_changing_flags() {
        let root = tempfile::tempdir().unwrap();
        let dir = File::open(root.path()).unwrap();
        for (leaf, access) in [
            ("lock", OFlags::RDWR | OFlags::NONBLOCK),
            ("snapshot", OFlags::WRONLY | OFlags::EXCL),
        ] {
            let create = access | OFlags::CREATE;
            let mut attempts = 0;
            let file = open_leaf(create, |flags, mode| {
                assert_eq!(flags, create | OFlags::NOFOLLOW | OFlags::CLOEXEC);
                assert_eq!(mode, Mode::RUSR | Mode::WUSR);
                attempts += 1;
                if attempts == 1 {
                    return Err(Errno::NOENT);
                }
                openat(&dir, leaf, flags, mode)
            })
            .unwrap();
            assert_eq!(attempts, 2);
            assert!(file.metadata().unwrap().is_file());
        }
    }

    #[test]
    fn leaf_open_never_retries_reads_other_errors_or_a_second_enoent() {
        let exclusive = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL;
        for (flags, errors) in [
            (OFlags::RDONLY, &[Errno::NOENT][..]),
            (exclusive, &[Errno::EXIST]),
            (OFlags::RDWR | OFlags::CREATE, &[Errno::NOENT, Errno::NOENT]),
            (exclusive, &[Errno::NOENT, Errno::EXIST]),
        ] {
            let mut attempts = errors.iter();
            let err =
                open_leaf(flags, |_, _| Err(*attempts.next().expect("extra retry"))).unwrap_err();
            assert!(attempts.next().is_none());
            assert_eq!(
                err.raw_os_error(),
                Some(errors.last().unwrap().raw_os_error())
            );
        }
    }

    #[test]
    fn concurrent_first_lock_opens_share_an_inode() {
        let root = tempfile::tempdir().unwrap();
        let store = TenantStore::for_tenant(root.path(), TenantId::remote("a").unwrap()).unwrap();
        std::fs::create_dir_all(store.sessions_dir()).unwrap();
        let start = std::sync::Barrier::new(2);
        let open = || {
            start.wait();
            store.scoped_lock_file("sessions/first.lock").unwrap()
        };
        std::thread::scope(|scope| {
            let peer = scope.spawn(open);
            let a = open();
            let b = peer.join().unwrap();
            let (a, b) = (a.metadata().unwrap(), b.metadata().unwrap());
            assert_eq!((a.dev(), a.ino()), (b.dev(), b.ino()));
        });
    }

    #[test]
    fn scoped_snapshot_lock_and_consume_never_follow_a_foreign_directory() {
        let root = tempfile::tempdir().unwrap();
        let store =
            |id| TenantStore::for_tenant(root.path(), TenantId::remote(id).unwrap()).unwrap();
        let a = store("a");
        let b = store("b");
        let rel = "handoffs/shared.json";
        b.replace_scoped(rel, b"private").unwrap();
        std::fs::create_dir(a.root()).unwrap();
        symlink(b.root().join("handoffs"), a.root().join("handoffs")).unwrap();
        assert!(a.read_optional(rel).is_err());
        assert!(a.replace_scoped(rel, b"overwrite").is_err());
        assert!(a.scoped_lock_file("handoffs/shared.lock").is_err());
        assert!(a.remove_scoped(rel).is_err());
        assert!(!b.root().join("handoffs/shared.lock").exists());
        assert_eq!(b.read_scoped(rel).unwrap(), b"private");
    }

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
