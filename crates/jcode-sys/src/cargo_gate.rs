//! Keep browser daemons from retaining the build gate across exec.

pub fn prevent_inherited_cargo_gate(
    command: &mut std::process::Command,
    gate: Option<&std::path::Path>,
) {
    if let Some(metadata) = gate.and_then(|path| {
        let Ok(metadata) = std::fs::metadata(path) else {
            return None;
        };
        Some(metadata)
    }) {
        use std::os::unix::{fs::MetadataExt, process::CommandExt};
        let (device, inode) = (metadata.dev(), metadata.ino());
        // SAFETY: The callback uses only async-signal-safe descriptor operations.
        unsafe {
            command.pre_exec(move || exclude_gate_descriptor(device, inode));
        }
    }
}

fn exclude_gate_descriptor(device: u64, inode: u64) -> std::io::Result<()> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat writes one complete stat to the supplied writable buffer.
    if unsafe { libc::fstat(9, stat.as_mut_ptr()) } != 0 {
        return Ok(());
    }
    // SAFETY: fstat initialized the complete structure on success.
    let stat = unsafe { stat.assume_init() };
    #[cfg(target_os = "macos")]
    let actual_device = stat.st_dev as u64;
    #[cfg(not(target_os = "macos"))]
    let actual_device = stat.st_dev;
    if actual_device == device && stat.st_ino == inode {
        crate::set_cloexec_raw(9, true)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // Own descriptors in a separate process so parallel forks cannot retain them.
    fn session_test_runs_in_child(test_name: &str) -> bool {
        if std::env::var("JCODE_BROWSER_SESSION_TEST").as_deref() == Ok(test_name) {
            return false;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("cargo_gate::tests::{test_name}"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env("JCODE_BROWSER_SESSION_TEST", test_name)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "isolated {test_name} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        true
    }

    #[test]
    fn session_child_drops_only_verified_gate_descriptor() {
        use std::os::{fd::AsRawFd, unix::process::CommandExt};
        let gate = tempfile::NamedTempFile::new().unwrap();
        let unrelated = tempfile::NamedTempFile::new().unwrap();
        for (expected_gate, should_be_closed) in [(gate.path(), true), (unrelated.path(), false)] {
            let fd = gate.as_file().as_raw_fd();
            let mut command = std::process::Command::new("/bin/sh");
            command.args([
                "-c",
                if should_be_closed {
                    "test ! -e /dev/fd/9"
                } else {
                    "test -e /dev/fd/9"
                },
            ]);
            unsafe {
                command.pre_exec(move || {
                    if libc::dup2(fd, 9) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // dup2 keeps CLOEXEC when the file already is descriptor 9.
                    crate::set_cloexec_raw(9, false)
                });
            }
            prevent_inherited_cargo_gate(&mut command, Some(expected_gate));
            assert!(command.status().unwrap().success());
        }
        assert!(
            gate.as_file().metadata().is_ok(),
            "parent descriptor must stay open"
        );
    }

    #[test]
    fn session_child_cannot_retain_parent_gate_lock() {
        if session_test_runs_in_child("session_child_cannot_retain_parent_gate_lock") {
            return;
        }
        use std::os::{fd::AsRawFd, unix::process::CommandExt};
        // Occupy 9 so spawn's exec status pipe cannot land there. The dup2 below
        // would replace it and spawn would return before the child execs.
        let reserved = std::fs::File::open("/dev/null").unwrap();
        // SAFETY: F_GETFD takes no pointer argument.
        if unsafe { libc::fcntl(9, libc::F_GETFD) } < 0 {
            // SAFETY: dup2 only takes integers, and 9 is unused here.
            assert_eq!(unsafe { libc::dup2(reserved.as_raw_fd(), 9) }, 9);
        }
        let gate = tempfile::NamedTempFile::new().unwrap();
        let owner = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(gate.path())
            .unwrap();
        let contender = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(gate.path())
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(owner.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        let owner_fd = owner.as_raw_fd();
        let other_fds = [gate.as_file().as_raw_fd(), contender.as_raw_fd()];
        let mut command = std::process::Command::new("/bin/sleep");
        command.arg("1");
        unsafe {
            command.pre_exec(move || {
                for fd in other_fds.into_iter().chain(std::iter::once(owner_fd)) {
                    let flags = libc::fcntl(fd, libc::F_GETFD);
                    if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if libc::dup2(owner_fd, 9) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // dup2 keeps CLOEXEC when the owner already is descriptor 9.
                crate::set_cloexec_raw(9, false)
            });
        }
        prevent_inherited_cargo_gate(&mut command, Some(gate.path()));
        let mut child = command.spawn().unwrap();
        assert_ne!(
            unsafe { libc::flock(contender.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0,
            "parent must retain its lock"
        );
        let path = gate.path().to_path_buf();
        drop(contender);
        // Darwin flock lifetime can include other open handles to this vnode in
        // the owner process. Close all of them before checking the child alone.
        let (_, persisted_path) = gate.keep().unwrap();
        drop(owner);
        let contender = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(
            unsafe { libc::flock(contender.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0,
            "child must not retain the gate after owner exits"
        );
        child.kill().unwrap();
        child.wait().unwrap();
        drop(contender);
        std::fs::remove_file(persisted_path).unwrap();
    }
}
