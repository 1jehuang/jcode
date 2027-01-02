//! File-descriptor and directory-relative filesystem calls.
//!
//! Each wrapper passes only live descriptors (borrowed through [`AsFd`]) and
//! NUL-terminated [`CStr`] paths, so the kernel never sees a dangling pointer.
//! Descriptors returned by the kernel are wrapped in owning types immediately.

use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, RawFd};

fn check(rc: libc::c_int) -> io::Result<libc::c_int> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

/// `flock(2)`. `operation` is a `libc::LOCK_*` combination.
pub fn flock(fd: impl AsFd, operation: i32) -> io::Result<()> {
    // SAFETY: flock takes a descriptor and integer flags and touches no memory.
    check(unsafe { libc::flock(fd.as_fd().as_raw_fd(), operation) }).map(drop)
}

/// Non-blocking exclusive lock. `Ok(false)` means another holder has it.
pub fn try_lock_exclusive(fd: impl AsFd) -> io::Result<bool> {
    match flock(fd, libc::LOCK_EX | libc::LOCK_NB) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(false),
        Err(err) => Err(err),
    }
}

/// `open(2)` returning an owned file.
pub fn open(path: &CStr, flags: i32, mode: u32) -> io::Result<File> {
    // SAFETY: `path` is NUL-terminated and outlives the call. The variadic mode
    // is passed as c_uint, as the C ABI promotes it.
    let fd = check(unsafe { libc::open(path.as_ptr(), flags, mode as libc::c_uint) })?;
    // SAFETY: a successful open returns a fresh descriptor nobody else owns.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Open an existing directory without following a final symlink
/// (`O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`).
///
/// Strips trailing `/` bytes (except for `"/"` itself) so POSIX path
/// resolution cannot follow a symlink named with a trailing slash.
pub fn open_dir_nofollow(path: &std::path::Path) -> io::Result<File> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory path must not be empty",
        ));
    }
    let mut end = bytes.len();
    while end > 1 && bytes[end - 1] == b'/' {
        end -= 1;
    }
    let c_path = std::ffi::CString::new(&bytes[..end]).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory path contains interior NUL byte",
        )
    })?;
    open(
        &c_path,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0,
    )
}

/// Open an existing single-component subdirectory relative to `dir` without
/// following symlinks (`O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`).
pub fn open_subdir_nofollow(dir: impl AsFd, name: &std::ffi::OsStr) -> io::Result<File> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.contains(&b'/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "subdirectory component must be a single non-empty path segment",
        ));
    }
    let c_name = std::ffi::CString::new(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "subdirectory component contains interior NUL byte",
        )
    })?;
    openat(
        dir,
        &c_name,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0,
    )
}

/// Create a single-component subdirectory relative to `dir` with `mode`.
pub fn mkdir_subdir(dir: impl AsFd, name: &std::ffi::OsStr, mode: u32) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.contains(&b'/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "subdirectory component must be a single non-empty path segment",
        ));
    }
    let c_name = std::ffi::CString::new(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "subdirectory component contains interior NUL byte",
        )
    })?;
    mkdirat(dir, &c_name, mode)
}

/// Maximum usable byte length (excluding the trailing NUL terminator) for a
/// Unix domain socket path in `sockaddr_un.sun_path` on this platform.
#[inline]
pub const fn max_unix_socket_path_len() -> usize {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        103
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    {
        107
    }
}

/// `openat(2)` relative to `dir`, returning an owned file.
pub fn openat(dir: impl AsFd, name: &CStr, flags: i32, mode: u32) -> io::Result<File> {
    // SAFETY: `dir` is a live descriptor and `name` is NUL-terminated.
    let fd = check(unsafe {
        libc::openat(
            dir.as_fd().as_raw_fd(),
            name.as_ptr(),
            flags,
            mode as libc::c_uint,
        )
    })?;
    // SAFETY: a successful openat returns a fresh descriptor nobody else owns.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// `mkdirat(2)`.
pub fn mkdirat(dir: impl AsFd, name: &CStr, mode: u32) -> io::Result<()> {
    // SAFETY: live descriptor and NUL-terminated name.
    check(unsafe { libc::mkdirat(dir.as_fd().as_raw_fd(), name.as_ptr(), mode as libc::mode_t) })
        .map(drop)
}

/// Whether `name` exists in `dir` without following a final symlink
/// (`fstatat` with `AT_SYMLINK_NOFOLLOW`). `Ok(false)` only for `ENOENT`.
pub fn exists_at_nofollow(dir: impl AsFd, name: &CStr) -> io::Result<bool> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `stat` is writable for a full `struct stat`, which is all
    // fstatat writes. The result is never read, so it need not be initialized.
    let rc = unsafe {
        libc::fstatat(
            dir.as_fd().as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    match check(rc) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// `fchmod(2)`.
pub fn fchmod(fd: impl AsFd, mode: u32) -> io::Result<()> {
    // SAFETY: integer arguments only.
    check(unsafe { libc::fchmod(fd.as_fd().as_raw_fd(), mode as libc::mode_t) }).map(drop)
}

/// `unlinkat(2)`. `flags` may be `libc::AT_REMOVEDIR`.
pub fn unlinkat(dir: impl AsFd, name: &CStr, flags: i32) -> io::Result<()> {
    // SAFETY: live descriptor and NUL-terminated name.
    check(unsafe { libc::unlinkat(dir.as_fd().as_raw_fd(), name.as_ptr(), flags) }).map(drop)
}

/// `renameat(2)`. Replaces `to` atomically (a symlink is replaced, not followed).
pub fn renameat(from_dir: impl AsFd, from: &CStr, to_dir: impl AsFd, to: &CStr) -> io::Result<()> {
    // SAFETY: live descriptors and NUL-terminated names.
    check(unsafe {
        libc::renameat(
            from_dir.as_fd().as_raw_fd(),
            from.as_ptr(),
            to_dir.as_fd().as_raw_fd(),
            to.as_ptr(),
        )
    })
    .map(drop)
}

/// `linkat(2)` without flags. Never replaces an existing `to`.
pub fn linkat(from_dir: impl AsFd, from: &CStr, to_dir: impl AsFd, to: &CStr) -> io::Result<()> {
    // SAFETY: live descriptors and NUL-terminated names.
    check(unsafe {
        libc::linkat(
            from_dir.as_fd().as_raw_fd(),
            from.as_ptr(),
            to_dir.as_fd().as_raw_fd(),
            to.as_ptr(),
            0,
        )
    })
    .map(drop)
}

/// Set or clear `FD_CLOEXEC` on a raw descriptor. Async-signal-safe (only
/// `fcntl`), so usable inside `pre_exec` on a descriptor number known to be
/// open in the child.
pub fn set_cloexec_raw(fd: RawFd, cloexec: bool) -> io::Result<()> {
    // SAFETY: F_GETFD takes no pointer argument.
    let flags = check(unsafe { libc::fcntl(fd, libc::F_GETFD) })?;
    let flags = if cloexec {
        flags | libc::FD_CLOEXEC
    } else {
        flags & !libc::FD_CLOEXEC
    };
    // SAFETY: F_SETFD takes an integer flag argument.
    check(unsafe { libc::fcntl(fd, libc::F_SETFD, flags) }).map(drop)
}

/// Set or clear `FD_CLOEXEC`.
pub fn set_cloexec(fd: impl AsFd, cloexec: bool) -> io::Result<()> {
    set_cloexec_raw(fd.as_fd().as_raw_fd(), cloexec)
}

/// Set `O_NONBLOCK` on a descriptor.
pub fn set_nonblocking(fd: impl AsFd) -> io::Result<()> {
    let fd = fd.as_fd().as_raw_fd();
    // SAFETY: F_GETFL takes no pointer argument.
    let flags = check(unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
    // SAFETY: F_SETFL takes an integer flag argument.
    check(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) }).map(drop)
}

/// Duplicate `fd` to the lowest free descriptor `>= min`, with `FD_CLOEXEC`.
pub fn dup_cloexec_at_least(fd: impl AsFd, min: RawFd) -> io::Result<File> {
    // SAFETY: F_DUPFD_CLOEXEC takes an integer argument.
    let new = check(unsafe { libc::fcntl(fd.as_fd().as_raw_fd(), libc::F_DUPFD_CLOEXEC, min) })?;
    // SAFETY: fcntl returned a fresh descriptor nobody else owns.
    Ok(unsafe { File::from_raw_fd(new) })
}

/// Duplicate a pipe read end inherited across exec. An inherited number is
/// not a Rust ownership token: only the fresh, close-on-exec copy is owned.
/// The caller remains responsible for releasing the original descriptor.
pub fn duplicate_inherited_pipe(fd: RawFd) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::unix::fs::FileTypeExt;
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected inherited output pipe",
        )
    };
    // SAFETY: F_GETFD only queries the flags of the supplied descriptor number.
    if fd <= libc::STDERR_FILENO
        || check(unsafe { libc::fcntl(fd, libc::F_GETFD) })? & libc::FD_CLOEXEC != 0
    {
        return Err(invalid());
    }
    // SAFETY: F_DUPFD_CLOEXEC takes an integer minimum descriptor number.
    let copy = check(unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) })?;
    // SAFETY: the kernel allocated this new descriptor exclusively to us.
    let file = unsafe { File::from_raw_fd(copy) };
    // SAFETY: F_GETFL queries a live descriptor and takes no pointer arguments.
    let flags = check(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) })?;
    if flags & libc::O_ACCMODE != libc::O_RDONLY || !file.metadata()?.file_type().is_fifo() {
        return Err(invalid());
    }
    Ok(file.into())
}

/// Duplicate `fd` (`dup(2)`), returning an owned file.
pub fn dup(fd: impl AsFd) -> io::Result<File> {
    // SAFETY: integer argument only.
    let new = check(unsafe { libc::dup(fd.as_fd().as_raw_fd()) })?;
    // SAFETY: dup returned a fresh descriptor nobody else owns.
    Ok(unsafe { File::from_raw_fd(new) })
}

/// An owned duplicate of standard output, writable without std's buffering.
pub fn dup_stdout() -> io::Result<File> {
    dup(io::stdout())
}

/// `dup2(2)` on raw descriptor numbers. Async-signal-safe for `pre_exec`.
/// Replaces whatever `to` referred to, so only use it where `to` is reserved.
pub fn dup2_raw(from: RawFd, to: RawFd) -> io::Result<()> {
    // SAFETY: integer arguments only; dup2 dereferences no memory.
    check(unsafe { libc::dup2(from, to) }).map(drop)
}

/// Bytes available to unprivileged users on the filesystem holding `path`.
pub fn statvfs_available_bytes(path: &CStr) -> io::Result<u64> {
    statvfs_space(path).map(|(available, _)| available)
}

/// (Available to this user, total capacity) in bytes on the filesystem holding `path`.
pub fn statvfs_space(path: &CStr) -> io::Result<(u64, u64)> {
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: NUL-terminated path, and `stat` is writable for a full struct.
    check(unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) })?;
    // SAFETY: statvfs fully initializes the struct on success.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    Ok((
        (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64),
        (stat.f_blocks as u64).saturating_mul(stat.f_frsize as u64),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn directory_relative_operations() {
        let dir = tempfile::tempdir().unwrap();
        let path = std::ffi::CString::new(dir.path().to_str().unwrap()).unwrap();
        let d = open(
            &path,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            0,
        )
        .unwrap();
        mkdirat(&d, c"sub", 0o700).unwrap();
        assert_eq!(
            mkdirat(&d, c"sub", 0o700).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(exists_at_nofollow(&d, c"sub").unwrap());
        assert!(!exists_at_nofollow(&d, c"missing").unwrap());
        let mut f = openat(
            &d,
            c"a",
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600,
        )
        .unwrap();
        f.write_all(b"hi").unwrap();
        fchmod(&f, 0o600).unwrap();
        linkat(&d, c"a", &d, c"b").unwrap();
        assert_eq!(
            linkat(&d, c"a", &d, c"b").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        renameat(&d, c"b", &d, c"c").unwrap();
        let mut s = String::new();
        openat(&d, c"c", libc::O_RDONLY, 0)
            .unwrap()
            .read_to_string(&mut s)
            .unwrap();
        assert_eq!(s, "hi");
        unlinkat(&d, c"a", 0).unwrap();
        unlinkat(&d, c"sub", libc::AT_REMOVEDIR).unwrap();
        assert!(openat(&d, c"a", libc::O_RDONLY, 0).is_err());
        assert!(statvfs_available_bytes(&path).unwrap() > 0);
        let (available, total) = statvfs_space(&path).unwrap();
        assert!(available > 0 && available <= total);
    }

    #[test]
    fn only_inheritable_pipe_readers_are_duplicated() {
        let (reader, writer) = crate::pipe().unwrap();
        let copy = duplicate_inherited_pipe(reader.as_raw_fd()).unwrap();
        assert_ne!(copy.as_raw_fd(), reader.as_raw_fd());
        assert!(duplicate_inherited_pipe(copy.as_raw_fd()).is_err());
        assert!(duplicate_inherited_pipe(writer.as_raw_fd()).is_err());
        assert!(duplicate_inherited_pipe(libc::STDIN_FILENO).is_err());
        let regular = File::open("/dev/null").unwrap();
        set_cloexec(&regular, false).unwrap();
        assert!(duplicate_inherited_pipe(regular.as_raw_fd()).is_err());
        drop(reader);
        File::from(writer).write_all(b"ok").unwrap();
        let mut buf = [0; 2];
        File::from(copy).read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ok");
    }

    #[test]
    fn open_dir_nofollow_rejects_symlinks_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        assert!(open_dir_nofollow(&real).is_ok());

        let file = dir.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(open_dir_nofollow(&file).is_err());

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(open_dir_nofollow(&link).is_err());

        // Trailing slash must not bypass O_NOFOLLOW.
        let link_with_slash = std::path::PathBuf::from(format!("{}/", link.display()));
        assert!(open_dir_nofollow(&link_with_slash).is_err());

        // Directory-relative subdir creation and nofollow open.
        let parent_fd = open_dir_nofollow(dir.path()).unwrap();
        mkdir_subdir(&parent_fd, std::ffi::OsStr::new("child"), 0o700).unwrap();
        assert!(open_subdir_nofollow(&parent_fd, std::ffi::OsStr::new("child")).is_ok());
        assert!(open_subdir_nofollow(&parent_fd, std::ffi::OsStr::new("link")).is_err());
        assert!(open_subdir_nofollow(&parent_fd, std::ffi::OsStr::new("file")).is_err());
        assert!(open_subdir_nofollow(&parent_fd, std::ffi::OsStr::new("a/b")).is_err());

        // SAFETY: `libc::sockaddr_un` is a plain-old-data C struct valid when zeroed.
        let addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        assert_eq!(
            max_unix_socket_path_len() + 1,
            std::mem::size_of_val(&addr.sun_path)
        );
    }

    #[test]
    fn locks_and_fd_flags() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("lock");
        let a = File::create(&p).unwrap();
        let b = File::open(&p).unwrap();
        assert!(try_lock_exclusive(&a).unwrap());
        assert!(!try_lock_exclusive(&b).unwrap());
        flock(&a, libc::LOCK_UN).unwrap();
        assert!(try_lock_exclusive(&b).unwrap());

        set_cloexec(&a, false).unwrap();
        set_cloexec(&a, true).unwrap();
        set_nonblocking(&a).unwrap();
        let high = dup_cloexec_at_least(&a, 64).unwrap();
        assert!(high.as_raw_fd() >= 64);
        let copy = dup(&a).unwrap();
        dup2_raw(a.as_raw_fd(), copy.as_raw_fd()).unwrap();
        assert!(dup_stdout().is_ok());
    }
}
