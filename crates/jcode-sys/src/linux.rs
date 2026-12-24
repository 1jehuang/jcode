//! Linux-only interfaces: inotify, pidfds, prctl, socket peer credentials,
//! evdev input devices and glibc allocator controls.

use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

/// An inotify instance (`IN_CLOEXEC`). The descriptor closes on drop.
#[derive(Debug)]
pub struct Inotify(OwnedFd);

/// One decoded inotify event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InotifyEvent {
    pub wd: i32,
    pub mask: u32,
    /// Entry name inside the watched directory, without NUL padding.
    pub name: Vec<u8>,
}

impl Inotify {
    pub fn new() -> io::Result<Self> {
        // SAFETY: integer flag argument only.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh descriptor exclusively owned by this value.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// Watch `path` for `mask` events. Returns the watch descriptor.
    pub fn add_watch(&self, path: &Path, mask: u32) -> io::Result<i32> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        // SAFETY: live descriptor and NUL-terminated path.
        let wd = unsafe { libc::inotify_add_watch(self.0.as_raw_fd(), path.as_ptr(), mask) };
        if wd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(wd)
        }
    }

    /// Read one batch of events, using `buf` as scratch space. Blocks unless
    /// a prior poll reported readiness. An empty result means EOF.
    pub fn read_events(&self, buf: &mut [u8]) -> io::Result<Vec<InotifyEvent>> {
        let n = crate::read(&self.0, buf)?;
        Ok(parse_inotify_events(&buf[..n]))
    }
}

impl AsFd for Inotify {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// Decode a buffer of `struct inotify_event` records without unsafe casts.
pub fn parse_inotify_events(bytes: &[u8]) -> Vec<InotifyEvent> {
    const HEADER: usize = std::mem::size_of::<libc::inotify_event>();
    let mut out = Vec::new();
    let mut off = 0;
    while let Some(header) = bytes.get(off..).and_then(<[u8]>::first_chunk::<HEADER>) {
        let word =
            |at| u32::from_ne_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
        let wd = word(0usize) as i32;
        let mask = word(4);
        let len = word(12) as usize;
        let end = (off + HEADER).saturating_add(len).min(bytes.len());
        let raw = &bytes[off + HEADER..end];
        let name_len = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
        out.push(InotifyEvent {
            wd,
            mask,
            name: raw[..name_len].to_vec(),
        });
        off = end;
    }
    out
}

/// `pidfd_open(2)`: a descriptor that names `pid` without PID-reuse races.
pub fn pidfd_open(pid: i32) -> io::Result<OwnedFd> {
    // SAFETY: integer arguments only.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh descriptor exclusively owned by the caller.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) })
}

/// `pidfd_send_signal(2)` with no siginfo.
pub fn pidfd_send_signal(pidfd: impl AsFd, signal: i32) -> io::Result<()> {
    // SAFETY: live descriptor, integer signal, null siginfo (allowed), no flags.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_fd().as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Ask the kernel to send `signal` to this process when its parent thread
/// exits (`PR_SET_PDEATHSIG`). Async-signal-safe, so usable in `pre_exec`.
pub fn set_parent_death_signal(signal: i32) -> io::Result<()> {
    // SAFETY: PR_SET_PDEATHSIG takes the signal as a scalar argument.
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, signal as libc::c_ulong) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Set the calling thread's name (`PR_SET_NAME`), truncated to 15 bytes.
/// On the main thread this is the name `killall` and `top` match.
pub fn set_thread_name(name: &str) {
    let mut buf = [0u8; 16];
    let len = name.len().min(buf.len() - 1);
    buf[..len].copy_from_slice(&name.as_bytes()[..len]);
    // SAFETY: `buf` is NUL-terminated and outlives the call; prctl copies it.
    unsafe { libc::prctl(libc::PR_SET_NAME, buf.as_ptr(), 0, 0, 0) };
}

/// Replace the file name in `argv[0]`, keeping its directory. tmux and `ps` read
/// it from `/proc/<pid>/cmdline`, which [`set_thread_name`] does not change.
///
/// The argument area has a fixed size, so a shorter name is padded with `/`,
/// which leaves an equivalent path and every other argument in place. Returns
/// `false`, changing nothing, if `name` does not fit or the process has more
/// than one thread, because `std::env::args` reads the same memory.
pub fn set_argv0_file_name(name: &str) -> bool {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return false;
    };
    let Some(area) = single_threaded_arg_area(&stat) else {
        return false;
    };
    let start = std::ptr::with_exposed_provenance_mut::<u8>(area.start);
    // SAFETY: the kernel reports this range as our argument strings, which stay
    // mapped and writable on the initial stack. No other thread exists to
    // access them, and `std::env::args` hands out copies, not borrows.
    let args = unsafe { std::slice::from_raw_parts_mut(start, area.len()) };
    let len = args.iter().position(|byte| *byte == 0).unwrap_or(0);
    let Some(renamed) = padded_argv0(&args[..len], name) else {
        return false;
    };
    args[..len].copy_from_slice(&renamed);
    true
}

/// `arg_start..arg_end` from `/proc/self/stat`, if the process has one thread.
fn single_threaded_arg_area(stat: &str) -> Option<std::ops::Range<usize>> {
    // The command name may contain spaces and parentheses. Field 3 follows it.
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let field = |number: usize| fields.get(number - 3).copied();
    let (threads, start, end) = (field(20)?, field(48)?, field(49)?);
    let (Ok(start), Ok(end)) = (start.parse::<usize>(), end.parse::<usize>()) else {
        return None;
    };
    (threads == "1" && start != 0 && start < end).then_some(start..end)
}

/// `argv0` with its file name replaced by `name`, at exactly the same length.
fn padded_argv0(argv0: &[u8], name: &str) -> Option<Vec<u8>> {
    let dir = argv0.iter().rposition(|byte| *byte == b'/')? + 1;
    let padding = (argv0.len() - dir).checked_sub(name.len())?;
    let mut renamed = argv0[..dir].to_vec();
    renamed.resize(dir + padding, b'/');
    renamed.extend_from_slice(name.as_bytes());
    Some(renamed)
}

/// PID of the process on the other end of a connected Unix socket.
pub fn peer_pid(socket: impl AsFd) -> io::Result<i32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid and sized for SO_PEERCRED.
    let rc = unsafe {
        libc::getsockopt(
            socket.as_fd().as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(cred.pid)
}

/// Linux evdev input-device ioctls with fixed, checked layouts.
pub mod evdev {
    use super::*;

    /// One `struct input_event`.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct Event {
        pub sec: i64,
        pub usec: i64,
        pub kind: u16,
        pub code: u16,
        pub value: i32,
    }

    /// Size in bytes of the native `struct input_event`.
    pub const EVENT_SIZE: usize = std::mem::size_of::<RawEvent>();

    impl Event {
        /// Native-ABI bytes of this event, as the kernel would deliver it.
        /// Useful for feeding a pipe that stands in for a device in tests.
        pub fn to_bytes(&self) -> Vec<u8> {
            let raw = RawEvent {
                time: libc::timeval {
                    tv_sec: self.sec as _,
                    tv_usec: self.usec as _,
                },
                kind: self.kind,
                code: self.code,
                value: self.value,
            };
            // SAFETY: `raw` is a fully initialised plain-old-data struct with
            // no padding (timeval is two longs, followed by 2+2+4 bytes), read
            // for exactly its own size while it is alive.
            unsafe {
                std::slice::from_raw_parts((&raw as *const RawEvent).cast::<u8>(), EVENT_SIZE)
            }
            .to_vec()
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RawEvent {
        time: libc::timeval,
        kind: u16,
        code: u16,
        value: i32,
    }

    #[repr(C)]
    struct RawMask {
        kind: u32,
        size: u32,
        pointer: u64,
    }

    fn request(write: bool, nr: u8, size: usize) -> libc::c_ulong {
        (((if write { 1u32 } else { 2 }) << 30)
            | ((size as u32) << 16)
            | (u32::from(b'E') << 8)
            | u32::from(nr)) as libc::c_ulong
    }

    fn ioctl(fd: &impl AsFd, req: libc::c_ulong, arg: *mut libc::c_void) -> io::Result<()> {
        // SAFETY: private helper. Every caller encodes the exact byte size of
        // the object `arg` points to into `req`, so the kernel never reads or
        // writes past it.
        if unsafe { libc::syscall(libc::SYS_ioctl, fd.as_fd().as_raw_fd(), req, arg) } < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// `EVIOCGBIT(kind)`: which codes of event type `kind` the device supports.
    pub fn get_bits(fd: &impl AsFd, kind: u8, bits: &mut [u8]) -> io::Result<()> {
        ioctl(
            fd,
            request(false, 0x20 + kind, bits.len()),
            bits.as_mut_ptr().cast(),
        )
    }

    /// `EVIOCGKEY`: bitmap of keys currently held.
    pub fn get_key_state(fd: &impl AsFd, bits: &mut [u8]) -> io::Result<()> {
        ioctl(
            fd,
            request(false, 0x18, bits.len()),
            bits.as_mut_ptr().cast(),
        )
    }

    /// `EVIOCSMASK`: deliver only the codes set in `bits` for event `kind`.
    pub fn set_mask(fd: &impl AsFd, kind: u32, bits: &[u8]) -> io::Result<()> {
        let mut mask = RawMask {
            kind,
            size: bits.len() as u32,
            pointer: bits.as_ptr() as u64,
        };
        ioctl(
            fd,
            request(true, 0x93, std::mem::size_of::<RawMask>()),
            (&mut mask as *mut RawMask).cast(),
        )
    }

    /// `EVIOCSCLOCKID`: timestamp clock for subsequent events.
    pub fn set_clock(fd: &impl AsFd, clock: libc::clockid_t) -> io::Result<()> {
        let mut clock: libc::c_int = clock;
        ioctl(
            fd,
            request(true, 0xa0, std::mem::size_of::<libc::c_int>()),
            (&mut clock as *mut libc::c_int).cast(),
        )
    }

    /// Read one event. `Ok(None)` when a non-blocking device has none queued.
    pub fn read_event(fd: &impl AsFd) -> io::Result<Option<Event>> {
        let mut raw = RawEvent {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            kind: 0,
            code: 0,
            value: 0,
        };
        let size = std::mem::size_of::<RawEvent>();
        // SAFETY: `raw` is a writable, aligned input_event of exactly `size` bytes.
        let n = unsafe {
            libc::read(
                fd.as_fd().as_raw_fd(),
                (&mut raw as *mut RawEvent).cast(),
                size,
            )
        };
        if n == size as isize {
            #[allow(clippy::unnecessary_cast)]
            return Ok(Some(Event {
                sec: raw.time.tv_sec as i64,
                usec: raw.time.tv_usec as i64,
                kind: raw.kind,
                code: raw.code,
                value: raw.value,
            }));
        }
        if n < 0 {
            let err = io::Error::last_os_error();
            return if err.kind() == io::ErrorKind::WouldBlock {
                Ok(None)
            } else {
                Err(err)
            };
        }
        Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "short evdev read",
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        #[cfg_attr(miri, ignore = "Miri does not emulate ioctl")]
        fn non_input_devices_are_rejected() {
            let file = std::fs::File::open("/dev/null").unwrap();
            let mut bits = [0u8; 96];
            assert!(get_bits(&file, 1, &mut bits).is_err());
            assert!(get_key_state(&file, &mut bits).is_err());
            assert!(set_mask(&file, 1, &bits).is_err());
            assert!(set_clock(&file, libc::CLOCK_MONOTONIC).is_err());
            // /dev/null reads EOF, which is a short read.
            assert!(read_event(&file).is_err());
            assert_eq!(request(false, 0x18, 96), 0x8060_4518);
            assert_eq!(request(true, 0x93, 16), 0x4010_4593);
            assert_eq!(std::mem::size_of::<RawMask>(), 16);
        }

        #[test]
        fn events_round_trip_through_a_pipe() {
            let (read, write) = crate::pipe().unwrap();
            let event = Event {
                sec: 7,
                usec: 9,
                kind: 1,
                code: 30,
                value: 1,
            };
            let bytes = event.to_bytes();
            assert_eq!(bytes.len(), EVENT_SIZE);
            // Keep the writer open so the drained pipe reports EAGAIN, not EOF.
            let mut writer = std::fs::File::from(write);
            std::io::Write::write_all(&mut writer, &bytes).unwrap();
            assert_eq!(read_event(&read).unwrap(), Some(event));
            crate::set_nonblocking(&read).unwrap();
            assert_eq!(read_event(&read).unwrap(), None);
        }
    }
}

/// glibc `mallinfo2` totals, if the running glibc provides it (2.33+).
#[cfg(target_env = "gnu")]
#[derive(Debug, Clone, Copy, Default)]
pub struct Mallinfo2 {
    pub arena: usize,
    pub ordblks: usize,
    pub hblkhd: usize,
    pub uordblks: usize,
    pub fordblks: usize,
    pub keepcost: usize,
}

#[cfg(target_env = "gnu")]
pub fn mallinfo2() -> Option<Mallinfo2> {
    #[repr(C)]
    struct Raw {
        arena: libc::size_t,
        ordblks: libc::size_t,
        smblks: libc::size_t,
        hblks: libc::size_t,
        hblkhd: libc::size_t,
        usmblks: libc::size_t,
        fsmblks: libc::size_t,
        uordblks: libc::size_t,
        fordblks: libc::size_t,
        keepcost: libc::size_t,
    }
    type Fn = unsafe extern "C" fn() -> Raw;
    static SYM: std::sync::OnceLock<Option<Fn>> = std::sync::OnceLock::new();
    let f = (*SYM.get_or_init(|| {
        // SAFETY: NUL-terminated literal; RTLD_DEFAULT searches loaded glibc.
        let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mallinfo2".as_ptr()) };
        if sym.is_null() {
            None
        } else {
            // SAFETY: glibc's mallinfo2 has exactly this signature.
            Some(unsafe { std::mem::transmute::<*mut libc::c_void, Fn>(sym) })
        }
    }))?;
    // SAFETY: mallinfo2 takes no arguments and returns the struct by value.
    let raw = unsafe { f() };
    Some(Mallinfo2 {
        arena: raw.arena,
        ordblks: raw.ordblks,
        hblkhd: raw.hblkhd,
        uordblks: raw.uordblks,
        fordblks: raw.fordblks,
        keepcost: raw.keepcost,
    })
}

/// Cap glibc malloc arenas. Call before spawning threads.
#[cfg(target_env = "gnu")]
pub fn set_malloc_arena_max(max: i32) {
    // SAFETY: mallopt only adjusts allocator parameters.
    unsafe { libc::mallopt(libc::M_ARENA_MAX, max) };
}

/// Return free heap pages to the OS. `true` if any memory was released.
#[cfg(target_env = "gnu")]
pub fn malloc_trim() -> bool {
    // SAFETY: malloc_trim is thread-safe and only releases free pages.
    unsafe { libc::malloc_trim(0) == 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inotify_reports_created_file() {
        let dir = tempfile::tempdir().unwrap();
        let inotify = Inotify::new().unwrap();
        let wd = inotify.add_watch(dir.path(), libc::IN_CREATE).unwrap();
        assert!(
            inotify
                .add_watch(&dir.path().join("missing"), libc::IN_CREATE)
                .is_err()
        );
        std::fs::write(dir.path().join("hello"), b"").unwrap();
        assert!(crate::poll_readable(&inotify, 2000).unwrap());
        let mut buf = vec![0u8; 4096];
        let events = inotify.read_events(&mut buf).unwrap();
        assert!(
            events
                .iter()
                .any(|e| e.wd == wd && e.mask & libc::IN_CREATE != 0 && e.name == b"hello")
        );
    }

    #[test]
    fn argv0_keeps_its_directory_and_length() {
        let renamed = padded_argv0(b"/opt/jcode-linux-x86_64.bin", "jcode").unwrap();
        assert_eq!(renamed, b"/opt//////////////////jcode");
        assert_eq!(padded_argv0(b"/opt/sh", "jcode"), None);
        // Without a directory, padding would turn the name into a root path.
        assert_eq!(padded_argv0(b"jcode-linux-x86_64.bin", "jcode"), None);
    }

    #[test]
    fn arg_area_requires_a_single_thread() {
        let stat = |threads: u32| {
            let before = "0 ".repeat(16);
            let between = "0 ".repeat(27);
            format!("7 (a) b) S {before}{threads} {between}4096 4128 4128 8192 0")
        };
        assert_eq!(single_threaded_arg_area(&stat(1)), Some(4096..4128));
        assert_eq!(single_threaded_arg_area(&stat(2)), None);
        assert_eq!(single_threaded_arg_area("garbage"), None);
    }

    #[test]
    fn pidfd_and_prctl() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let fd = pidfd_open(child.id() as i32).unwrap();
        pidfd_send_signal(&fd, libc::SIGKILL).unwrap();
        assert!(crate::poll_readable(&fd, 5000).unwrap());
        child.wait().unwrap();

        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new("true");
        // SAFETY: the closure only calls async-signal-safe prctl.
        unsafe { command.pre_exec(|| set_parent_death_signal(libc::SIGKILL)) };
        assert!(command.status().unwrap().success());
        std::thread::spawn(|| set_thread_name("jcode-sys-test-long-name"))
            .join()
            .unwrap();
    }

    #[test]
    fn peer_pid_of_socketpair_is_self() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(peer_pid(&a).unwrap(), std::process::id() as i32);
    }

    #[cfg(target_env = "gnu")]
    #[test]
    #[cfg_attr(miri, ignore = "Miri cannot call glibc allocator controls")]
    fn allocator_controls() {
        let _ = mallinfo2();
        malloc_trim();
    }
}
