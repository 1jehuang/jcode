//! Linux-only, polling global Copilot hold listener. One Listener per workspace.
//! No threads, grabs, key logging, or ordinary-key reads. The caller must keep
//! polling (25–50 ms), including while unfocused, set_eligible for chat/modal
//! eligibility, and call set_active on focus
//! changes. A newly focused workspace wins the next press, not an existing hold.
//! Linux always delivers EV_SYN framing despite masks. SYN_REPORT is ignored,
//! SYN_DROPPED fails closed. No ordinary EV_KEY events are read.
//! `new(&[PathBuf])` accepts an explicit event-device allowlist and registers only. The first `poll` discovers/opens eligible devices.
//!
//! Optional Fn trigger (`set_fn_trigger`): a bare hold of `KEY_FN` emits
//! `FnPress`/`FnRelease`, independent of focus routing. To tell a deliberate
//! hold from Fn+key shortcuts, non-text function, media, and navigation keys
//! are also selected, only as a "chord happened" signal. Their identities are
//! never stored, logged, or reported. Text keys are never read for Fn.
//! With a modifier trigger (`set_fn_trigger_key`, e.g. Right Shift) every key
//! is selected, but only as the same anonymous "chord happened" bit.
#![cfg(target_os = "linux")]

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

const F23: usize = 193;
const ASSISTANT: usize = 0x247;
const KEYS: [usize; 10] = [F23, ASSISTANT, 42, 54, 125, 126, 29, 97, 56, 100];
pub const KEY_FN: usize = 464;
/// Right Shift, an alternative Jarvis trigger when Fn never reaches Linux.
pub const KEY_RIGHTSHIFT: usize = 54;
/// Modifiers (Shift, Meta, Ctrl, Alt) that make an Fn press a chord.
const MODIFIERS: [usize; 8] = [42, 54, 125, 126, 29, 97, 56, 100];
/// Non-text keys that Fn combines with on laptops (F-row, media, navigation).
/// Read only to cancel an Fn hold, never identified or recorded.
const CHORD_KEYS: [usize; 46] = [
    1, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88, 98, 99, 102, 103, 104, 105, 106, 107, 108,
    109, 110, 111, 113, 114, 115, 119, 140, 148, 152, 163, 164, 165, 166, 210, 224, 225, 227, 228,
    229, 230, 236, 248, 431,
];
/// A bare Fn hold becomes a recording only after this long without a chord.
/// Firmware fake-shift codes and Fn shortcuts arrive well within it.
const FN_ARM: Duration = Duration::from_millis(180);
/// Typematic repeat is ~30 ms apart. A repeat after this much silence is a
/// new physical press of a key the kernel never saw released.
const FN_STUCK_GAP: Duration = Duration::from_millis(1000);
/// Once an Fn hold autorepeats, this much silence means it was released.
const FN_REPEAT_LOST: Duration = Duration::from_millis(400);
const TTL: u64 = 3_000_000_000;
const RETRY: Duration = Duration::from_secs(2);
const DEADLINE: Duration = Duration::from_secs(120);
const KEY_BYTES: usize = 96;
static NEXT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Press,
    Release,
    /// Abort without finalizing a transcript. Safety/failure, not physical key-up.
    Cancel,
    /// Shift+Copilot: open a new single-panel window that records this hold.
    /// Its physical key-up still arrives here as Release.
    Spawn,
    /// A spawned window opened after its Shift+Copilot hold already ended.
    /// Start a click-style recording instead of losing the request.
    Tap,
    /// Bare Fn held past the arming delay (only with `set_fn_trigger`).
    FnPress,
    /// Physical key-up of an Fn hold that produced `FnPress`.
    FnRelease,
    /// Abort an Fn hold: a chord key, modifier, or safety failure.
    FnCancel,
    /// Bare Fn tapped (released before the arming delay, no chord).
    FnTap,
}

/// Bare-Fn hold state machine. Lives beside the routed Copilot capture.
#[derive(Debug)]
enum FnHold {
    /// Down, waiting out `FN_ARM` for a chord.
    Armed(PathBuf, Instant),
    /// `FnPress` emitted.
    Held(PathBuf, Instant),
    /// A chord or modifier spoiled this press. Wait for key-up.
    Spoiled(PathBuf),
}
impl FnHold {
    fn path(&self) -> &Path {
        match self {
            Self::Armed(path, _) | Self::Held(path, _) | Self::Spoiled(path) => path,
        }
    }
}

/// How long a freshly spawned window waits to adopt the hold that opened it.
const ADOPT_WINDOW: Duration = Duration::from_secs(10);

// Linux input_event, including the native ABI's actual timeval layout.
#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    time: libc::timeval,
    kind: u16,
    code: u16,
    value: i32,
}
#[repr(C)]
struct InputMask {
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
fn ioctl<T>(fd: &File, req: libc::c_ulong, value: &mut T) -> io::Result<()> {
    // SAFETY: each caller supplies the exact UAPI layout and request size.
    if unsafe { libc::syscall(libc::SYS_ioctl, fd.as_raw_fd(), req, value as *mut T) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn bit(bits: &[u8], key: usize) -> bool {
    bits[key / 8] & (1 << (key % 8)) != 0
}
fn mask(file: &File, kind: u32, bits: &[u8]) -> io::Result<()> {
    let mut value = InputMask {
        kind,
        size: bits.len() as u32,
        pointer: bits.as_ptr() as u64,
    };
    ioctl(
        file,
        request(true, 0x93, size_of::<InputMask>()),
        &mut value,
    )
}
/// Shared `CLOCK_BOOTTIME` timestamp in nanoseconds used by the global voice
/// routing registry.
pub fn monotonic_boottime_ns() -> io::Result<u64> {
    now()
}

fn now() -> io::Result<u64> {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid writable timespec, BOOTTIME is shared across processes.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64)
}
fn private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}
struct Lock(File);
impl Lock {
    fn take(path: &Path) -> io::Result<Self> {
        let f = private_file(path)?;
        // SAFETY: valid fd. Never block the UI thread.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(f))
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: owned valid fd. The persistent lock inode must never be unlinked.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

struct Registration {
    dir: PathBuf,
    path: PathBuf,
    file: File,
    focus: u64,
    active: bool,
    published: Option<(u64, bool, u64)>,
}
impl Registration {
    fn new(dir: PathBuf) -> io::Result<Self> {
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let meta = fs::symlink_metadata(&dir)?;
        // SAFETY: geteuid has no preconditions.
        if !meta.is_dir()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o777 != 0o700
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unsafe voice runtime directory",
            ));
        }
        let id = format!(
            "reg-{}-{}-{}",
            std::process::id(),
            now()?,
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = dir.join(id);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)?;
        Ok(Self {
            dir,
            path,
            file,
            focus: 0,
            active: false,
            published: None,
        })
    }
    fn write_registration(&mut self, stamp: u64, eligible: bool) -> io::Result<()> {
        let _guard = match Lock::take(&self.dir.join("routing.lock")) {
            Ok(guard) => guard,
            // Another host is routing a press. Preserve a live hold and retry
            // the heartbeat next poll rather than releasing on contention.
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) => return Err(e),
        };
        self.file.seek(SeekFrom::Start(0))?;
        self.file.set_len(0)?;
        writeln!(self.file, "{} {} {}", self.focus, stamp, u8::from(eligible))?;
        self.published = Some((self.focus, eligible, stamp));
        Ok(())
    }
    fn update(&mut self, active: Option<bool>, eligible: bool) -> io::Result<()> {
        let stamp = now()?;
        if let Some(active) = active {
            if active && !self.active {
                self.focus = stamp;
            }
            self.active = active;
        }
        if self
            .published
            .is_some_and(|(focus, was_eligible, written)| {
                focus == self.focus
                    && was_eligible == eligible
                    && stamp.saturating_sub(written) < 500_000_000
            })
        {
            return Ok(());
        }
        self.write_registration(stamp, eligible)
    }
    fn confirm_active_at(
        &mut self,
        observed_at: u64,
        force_publish: bool,
        eligible: bool,
    ) -> io::Result<()> {
        let stamp = now()?;
        let was_active = self.active;
        self.active = true;
        let next_focus = self.focus.max(observed_at.min(stamp));
        let focus_changed = next_focus != self.focus;
        let heartbeat_due = self.published.is_none_or(|(_, was_eligible, written)| {
            was_eligible != eligible || stamp.saturating_sub(written) >= 500_000_000
        });
        if !was_active || (force_publish && focus_changed) || heartbeat_due {
            self.focus = next_focus;
            return self.write_registration(stamp, eligible);
        }
        Ok(())
    }
    fn capture(&self, event_stamp: u64) -> io::Result<Option<Lock>> {
        let _guard = Lock::take(&self.dir.join("routing.lock"))?;
        let stamp = now()?;
        let mut winner = None;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if !entry.file_name().to_string_lossy().starts_with("reg-") {
                continue;
            }
            let mut text = String::new();
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(entry.path());
            let Ok(file) = file else { continue };
            if file.take(128).read_to_string(&mut text).is_err() {
                continue;
            }
            let fields = match text
                .split_whitespace()
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>()
            {
                Ok(fields) => fields,
                Err(_) => {
                    eprintln!("global voice: ignoring malformed peer registration");
                    continue;
                }
            };
            if let [focus, heartbeat, 1] = fields.as_slice()
                && *focus > 0
                && *heartbeat <= stamp
                && stamp - heartbeat <= TTL
            {
                let candidate = (*focus, entry.path());
                if winner.as_ref().is_none_or(|w| candidate > *w) {
                    winner = Some(candidate);
                }
            }
        }
        if winner.is_some_and(|(_, path)| path == self.path) {
            match Lock::take(&self.dir.join("capture.lock")) {
                Ok(mut lock) => {
                    let mut previous = String::new();
                    (&lock.0).take(64).read_to_string(&mut previous)?;
                    if previous
                        .trim()
                        .parse::<u64>()
                        .is_ok_and(|p| event_stamp <= p)
                    {
                        return Ok(None);
                    }
                    lock.0.seek(SeekFrom::Start(0))?;
                    lock.0.set_len(0)?;
                    writeln!(lock.0, "{event_stamp}")?;
                    Ok(Some(lock))
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
                Err(e) => Err(e),
            }
        } else {
            Ok(None)
        }
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.path)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("global voice: cannot remove registration: {error}");
        }
    }
}

#[derive(Default)]
struct Decoder {
    down: BTreeSet<usize>,
    suppressed: BTreeSet<usize>,
    trigger: Option<usize>,
    /// Press order of the keys in `down`. Keys already held at open are 0.
    order: BTreeMap<usize, u64>,
    presses: u64,
}
impl Decoder {
    fn snapshot(bits: &[u8; KEY_BYTES]) -> Self {
        let down: BTreeSet<_> = KEYS.into_iter().filter(|k| bit(bits, *k)).collect();
        let suppressed = down
            .iter()
            .copied()
            .filter(|k| *k == F23 || *k == ASSISTANT)
            .collect();
        Self {
            down,
            suppressed,
            trigger: None,
            order: BTreeMap::new(),
            presses: 0,
        }
    }
    /// Replace key state with the kernel's current view after dropped events.
    /// Returns whether the trigger key is still held.
    fn resync(&mut self, held: &[u8; KEY_BYTES]) -> bool {
        self.down = KEYS.into_iter().filter(|k| bit(held, *k)).collect();
        let down = &self.down;
        self.order.retain(|key, _| down.contains(key));
        self.suppressed.retain(|key| down.contains(key));
        if self.trigger.is_some_and(|key| !self.down.contains(&key)) {
            self.trigger = None;
        }
        self.trigger.is_some()
    }
    fn pressed_at(&self, key: usize) -> Option<u64> {
        self.down
            .contains(&key)
            .then(|| self.order.get(&key).copied().unwrap_or(0))
    }
    /// The Copilot key synthesizes Meta, then Shift, then F23. A Shift the
    /// user was already holding therefore went down before that Meta (the
    /// kernel drops the synthetic duplicate). Right Shift is never synthetic.
    fn user_shift(&self) -> bool {
        if self.down.contains(&54) {
            return true;
        }
        let Some(shift) = self.pressed_at(42) else {
            return false;
        };
        [125, 126]
            .iter()
            .filter_map(|key| self.pressed_at(*key))
            .min()
            .is_none_or(|meta| shift < meta)
    }
    fn event(&mut self, kind: u16, code: u16, value: i32) -> Option<Edge> {
        let key = usize::from(code);
        if kind != 1 || !KEYS.contains(&key) || !(0..=2).contains(&value) {
            return None;
        }
        if value == 2 {
            return None;
        }
        if value == 0 {
            self.down.remove(&key);
            self.order.remove(&key);
            self.suppressed.remove(&key);
            if self.trigger == Some(key) {
                self.trigger = None;
                return Some(Edge::Release);
            }
            return None;
        }
        if !self.down.insert(key) {
            return None;
        }
        self.presses += 1;
        self.order.insert(key, self.presses);
        if self.suppressed.contains(&key) || self.trigger.is_some() {
            return None;
        }
        let shift = self.down.contains(&42) || self.down.contains(&54);
        let meta = self.down.contains(&125) || self.down.contains(&126);
        let blocked = [29, 97, 56, 100].iter().any(|key| self.down.contains(key));
        if blocked {
            return None;
        }
        let edge = match key {
            // Bare Assistant, or its Super+Shift form, is the normal hold.
            ASSISTANT if shift == meta => Edge::Press,
            F23 if shift && meta && self.user_shift() => Edge::Spawn,
            F23 if shift && meta => Edge::Press,
            _ => return None,
        };
        self.trigger = Some(key);
        Some(edge)
    }
}
// sysfs prints native unsigned-long bitmap words, most significant first.
/// Keys that make a trigger press a chord. Fn only combines with non-text
/// keys. A modifier trigger such as Right Shift is used for capitals, so every
/// key counts, still only as an anonymous "another key was pressed" signal.
fn chord_keys(trigger: usize) -> impl Iterator<Item = usize> {
    let all = trigger != KEY_FN;
    (1..KEY_BYTES * 8).filter(move |key| {
        *key != trigger
            && (CHORD_KEYS.contains(key) || (all && *key < KEY_FN && !KEYS.contains(key)))
    })
}
fn advertised(text: &str, key: usize) -> io::Result<bool> {
    let words = text
        .split_whitespace()
        .rev()
        .map(|s| usize::from_str_radix(s, 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid capability bitmap"))?;
    Ok(words
        .get(key / usize::BITS as usize)
        .is_some_and(|w| w & (1usize << (key % usize::BITS as usize)) != 0))
}

struct Device {
    file: File,
    decoder: Decoder,
}
impl Device {
    fn open(path: &Path, fn_trigger: Option<usize>) -> io::Result<Option<Self>> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(path)?;
        if !file.metadata()?.file_type().is_char_device() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "keyboard must be a character device",
            ));
        }
        let mut keys = [0u8; KEY_BYTES];
        ioctl(&file, request(false, 0x21, KEY_BYTES), &mut keys)?; // EVIOCGBIT(EV_KEY)
        if !bit(&keys, F23)
            && !bit(&keys, ASSISTANT)
            && !fn_trigger.is_some_and(|key| bit(&keys, key))
        {
            return Ok(None);
        }
        let mut selected = [0u8; KEY_BYTES];
        for key in KEYS {
            selected[key / 8] |= 1 << (key % 8);
        }
        if let Some(trigger) = fn_trigger {
            for key in chord_keys(trigger).chain([trigger]) {
                selected[key / 8] |= 1 << (key % 8);
            }
        }
        // Set all per-type masks, including the event-type mask (type zero).
        // EV_SYN is special in evdev. Only SYN_DROPPED is acted upon.
        mask(&file, 1, &selected)?;
        for kind in 2..=0x1f {
            mask(&file, kind, &[0; KEY_BYTES])?;
        }
        mask(&file, 0, &[0b10, 0, 0, 0, 0, 0, 0, 0])?;
        // evdev starts on REALTIME. Changing clocks discards any events queued
        // between open and mask installation, before our first read.
        let mut clock: libc::c_int = libc::CLOCK_REALTIME;
        ioctl(
            &file,
            request(true, 0xa0, size_of::<libc::c_int>()),
            &mut clock,
        )?;
        clock = libc::CLOCK_MONOTONIC;
        ioctl(
            &file,
            request(true, 0xa0, size_of::<libc::c_int>()),
            &mut clock,
        )?;
        let mut held = [0u8; KEY_BYTES];
        ioctl(&file, request(false, 0x18, KEY_BYTES), &mut held)?;
        Ok(Some(Self {
            file,
            decoder: Decoder::snapshot(&held),
        }))
    }
    /// After SYN_DROPPED, discard the stale queue and re-read which keys are
    /// down (EVIOCGKEY). Returns whether the trigger key and Fn are still held.
    fn resync(&mut self, fn_key: usize) -> io::Result<(bool, bool)> {
        while let Some(event) = self.read_raw()? {
            if event.kind == 0 && event.code == 0 {
                break;
            }
        }
        let mut held = [0u8; KEY_BYTES];
        ioctl(&self.file, request(false, 0x18, KEY_BYTES), &mut held)?;
        Ok((self.decoder.resync(&held), bit(&held, fn_key)))
    }
    fn read(&mut self) -> io::Result<Option<InputEvent>> {
        self.read_raw()
    }
    fn read_raw(&mut self) -> io::Result<Option<InputEvent>> {
        let mut event = InputEvent {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            kind: 0,
            code: 0,
            value: 0,
        };
        // SAFETY: writable, aligned input_event with precisely the native size.
        let n = unsafe {
            libc::read(
                self.file.as_raw_fd(),
                (&mut event as *mut InputEvent).cast(),
                size_of::<InputEvent>(),
            )
        };
        if n == size_of::<InputEvent>() as isize {
            Ok(Some(event))
        } else if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::WouldBlock {
                Ok(None)
            } else {
                Err(e)
            }
        } else {
            Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "input disconnected",
            ))
        }
    }
}

fn event_node(path: &Path) -> bool {
    path.parent() == Some(Path::new("/dev/input"))
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("event"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn allowed_device_path(path: &Path) -> bool {
    event_node(path)
        || (matches!(
            path.parent().and_then(Path::to_str),
            Some("/dev/input/by-path" | "/dev/input/by-id")
        ) && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with("-event-kbd")))
}

pub struct Listener {
    registration: Registration,
    allowlist: Vec<PathBuf>,
    eligible: bool,
    devices: BTreeMap<PathBuf, Device>,
    /// A spawned window adopts its opener's hold without the routing lock,
    /// which the opening window still holds until key-up.
    capture: Option<(PathBuf, Instant, Option<Lock>)>,
    pending: Option<(PathBuf, u64, Edge)>,
    adopt_until: Option<Instant>,
    /// Opt-in bare-Fn hold trigger, independent of focus routing.
    fn_trigger: bool,
    /// Key code of the Jarvis trigger (`KEY_FN` by default).
    fn_key: usize,
    fn_hold: Option<FnHold>,
    /// Last KEY_FN event of any value, to spot a fresh press of a key the
    /// kernel still believes is down (it then arrives as a repeat).
    fn_last: Option<Instant>,
    /// The current Fn hold has autorepeated, so silence means key-up even if
    /// the firmware's break code is lost.
    fn_repeating: bool,
    next_scan: Instant,
    healthy: bool,
    registration_ok: bool,
}
impl Listener {
    pub fn new(allowlist: &[PathBuf]) -> io::Result<Self> {
        for path in allowlist {
            if !allowed_device_path(path) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected an explicit evdev event node or stable by-path/by-id keyboard path",
                ));
            }
        }
        let runtime = jcode_env::var_os("XDG_RUNTIME_DIR")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR missing"))?;
        let runtime = PathBuf::from(runtime);
        if !runtime.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "runtime path must be absolute",
            ));
        }
        let meta = fs::symlink_metadata(&runtime)?;
        // SAFETY: geteuid has no preconditions.
        if !meta.is_dir()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o777 != 0o700
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unsafe XDG_RUNTIME_DIR",
            ));
        }
        Ok(Self {
            registration: Registration::new(runtime.join("jcode-global-voice-v1"))?,
            allowlist: allowlist.to_vec(),
            eligible: false,
            devices: BTreeMap::new(),
            capture: None,
            pending: None,
            adopt_until: None,
            fn_trigger: false,
            fn_key: KEY_FN,
            fn_hold: None,
            fn_last: None,
            fn_repeating: false,
            next_scan: Instant::now(),
            healthy: false,
            registration_ok: false,
        })
    }
    pub fn set_active(&mut self, active: bool) {
        self.registration_ok = self
            .registration
            .update(
                Some(active),
                self.eligible && self.healthy && !self.devices.is_empty(),
            )
            .is_ok();
    }
    /// Confirm active focus observed at `observed_at` (`CLOCK_BOOTTIME` ns,
    /// captured before querying the compositor).
    ///
    /// Polling observers (such as `jcode companion`) can miss a brief focus
    /// visit to another registrant between polls, leaving their edge-triggered
    /// focus timestamp permanently older than an unfocused peer until the user
    /// focuses away and back. Recording the pre-query observation timestamp
    /// lets the active target reclaim priority immediately on a compositor
    /// focus change (and on periodic heartbeats) while still letting any peer
    /// that gained focus *after* `observed_at` win immediately.
    pub fn confirm_active_at(&mut self, observed_at: u64, force_publish: bool) {
        self.registration_ok = self
            .registration
            .confirm_active_at(
                observed_at,
                force_publish,
                self.eligible && self.healthy && !self.devices.is_empty(),
            )
            .is_ok();
    }
    /// Call for a valid chat with no modal. Defaults false (explicit opt-in).
    /// Disabling eligibility cancels any hold on the next poll.
    pub fn set_eligible(&mut self, eligible: bool) {
        self.eligible = eligible;
        self.registration_ok = self
            .registration
            .update(
                None,
                self.eligible && self.healthy && !self.devices.is_empty(),
            )
            .is_ok();
    }
    /// Also report bare Fn holds as `FnPress`/`FnRelease`. Off by default.
    /// Fn edges do not use the focus registry or eligibility: the caller
    /// decides where they go. Devices reopen on the next poll.
    pub fn set_fn_trigger(&mut self, enabled: bool) {
        self.set_fn_trigger_key(enabled, KEY_FN);
    }
    /// Like `set_fn_trigger`, with another bare key (e.g. `KEY_RIGHTSHIFT`)
    /// standing in for Fn. Tap/hold/chord semantics are identical.
    pub fn set_fn_trigger_key(&mut self, enabled: bool, key: usize) {
        if self.fn_trigger != enabled || self.fn_key != key {
            self.fn_trigger = enabled;
            self.fn_key = key;
            self.fn_hold = None;
            self.devices.clear();
            self.next_scan = Instant::now();
        }
    }
    /// Track Fn and chord keys. Returns true if the event was Fn-only input
    /// that the Copilot decoder must not see.
    fn fn_event(
        &mut self,
        path: &Path,
        kind: u16,
        code: u16,
        value: i32,
        edges: &mut Vec<Edge>,
    ) -> bool {
        if !self.fn_trigger || kind != 1 {
            return false;
        }
        let key = usize::from(code);
        let on_path = self
            .fn_hold
            .as_ref()
            .is_some_and(|hold| hold.path() == path);
        if key == self.fn_key {
            let silent = self.fn_last.is_none_or(|at| at.elapsed() >= FN_STUCK_GAP);
            self.fn_last = Some(Instant::now());
            let idle = match &self.fn_hold {
                None => true,
                Some(FnHold::Spoiled(spoiled)) => spoiled == path,
                Some(_) => false,
            };
            // A press, or a repeat after silence: the kernel can believe Fn
            // is still down (firmware fake-shift codes that never released),
            // so the next physical press only arrives as autorepeat.
            if (value == 1 && self.fn_hold.is_none()) || (value == 2 && idle && silent) {
                let chorded = self.devices.get(path).is_some_and(|device| {
                    MODIFIERS
                        .iter()
                        .any(|key| *key != self.fn_key && device.decoder.down.contains(key))
                });
                self.fn_repeating = false;
                self.fn_hold = Some(if chorded {
                    FnHold::Spoiled(path.to_path_buf())
                } else {
                    FnHold::Armed(path.to_path_buf(), Instant::now())
                });
            } else if value == 0 && on_path {
                match self.fn_hold.take() {
                    Some(FnHold::Held(..)) => edges.push(Edge::FnRelease),
                    Some(FnHold::Armed(..)) => edges.push(Edge::FnTap),
                    _ => {}
                }
            } else if value == 2 && on_path {
                self.fn_repeating = true;
            }
            // A modifier trigger stays visible to the Copilot decoder, so
            // Right Shift+Copilot still opens a window.
            return !KEYS.contains(&key);
        }
        // Any other selected key pressed during the hold makes it a chord.
        // Only that fact is kept, never which key.
        if value == 1 && on_path {
            self.spoil_fn(edges);
        }
        self.fn_key == KEY_FN && CHORD_KEYS.contains(&key)
    }
    fn spoil_fn(&mut self, edges: &mut Vec<Edge>) {
        if let Some(hold) = self.fn_hold.take() {
            if let FnHold::Held(_, start) = &hold {
                // Never log which key: only that the hold became a chord.
                eprintln!(
                    "global voice: Fn hold cancel after {:.1}s: another key was pressed",
                    start.elapsed().as_secs_f32()
                );
                edges.push(Edge::FnCancel);
            }
            self.fn_hold = Some(FnHold::Spoiled(hold.path().to_path_buf()));
        }
    }
    fn fn_tick(&mut self, edges: &mut Vec<Edge>) {
        match &self.fn_hold {
            // Repeats stopped before arming with no key-up seen: a short tap.
            Some(FnHold::Armed(..))
                if self.fn_repeating
                    && self
                        .fn_last
                        .is_some_and(|at| at.elapsed() >= FN_REPEAT_LOST) =>
            {
                self.fn_hold = None;
                edges.push(Edge::FnTap);
            }
            Some(FnHold::Armed(path, start)) if start.elapsed() >= FN_ARM => {
                self.fn_hold = Some(FnHold::Held(path.clone(), Instant::now()));
                edges.push(Edge::FnPress);
            }
            Some(FnHold::Held(path, start)) => {
                if !self.devices.contains_key(path) {
                    self.fn_cancel("Fn keyboard disappeared", edges);
                } else if start.elapsed() >= DEADLINE {
                    self.fn_cancel("Fn hold exceeded the 120s deadline", edges);
                } else if self.fn_repeating
                    && self
                        .fn_last
                        .is_some_and(|at| at.elapsed() >= FN_REPEAT_LOST)
                {
                    // Repeats stopped without a key-up event: released.
                    self.fn_hold = None;
                    edges.push(Edge::FnRelease);
                }
            }
            Some(hold) if !self.devices.contains_key(hold.path()) => self.fn_hold = None,
            _ => {}
        }
    }
    fn fn_cancel(&mut self, reason: &str, edges: &mut Vec<Edge>) {
        if let Some(FnHold::Held(_, start)) = self.fn_hold.take() {
            eprintln!(
                "global voice: Fn hold cancel after {:.1}s: {reason}",
                start.elapsed().as_secs_f32()
            );
            edges.push(Edge::FnCancel);
        }
    }
    /// Treat a Copilot key that is already down as this window's own hold.
    /// Used once by a window that Shift+Copilot just opened.
    pub fn adopt_held_key(&mut self) {
        self.adopt_until = Some(Instant::now() + ADOPT_WINDOW);
    }
    fn adopt(&mut self, edges: &mut Vec<Edge>) {
        let Some(until) = self.adopt_until else {
            return;
        };
        if Instant::now() >= until {
            self.adopt_until = None;
            return;
        }
        if self.capture.is_some() || !self.ready() {
            return;
        }
        self.adopt_until = None;
        let held = self.devices.iter_mut().find_map(|(path, device)| {
            let key = [F23, ASSISTANT]
                .into_iter()
                .find(|key| device.decoder.down.contains(key))?;
            device.decoder.suppressed.remove(&key);
            device.decoder.trigger = Some(key);
            Some(path.clone())
        });
        match held {
            Some(path) => {
                self.capture = Some((path, Instant::now(), None));
                edges.push(Edge::Press);
            }
            None => edges.push(Edge::Tap),
        }
    }
    pub fn ready(&self) -> bool {
        self.eligible && self.healthy && self.registration_ok && !self.devices.is_empty()
    }
    fn release(&mut self, edges: &mut Vec<Edge>) {
        if self.capture.take().is_some() {
            edges.push(Edge::Release);
        }
    }
    fn cancel(&mut self, reason: &str, edges: &mut Vec<Edge>) {
        self.pending = None;
        if let Some((_, start, _)) = self.capture.take() {
            eprintln!(
                "global voice: listener cancel after {:.1}s: {reason}",
                start.elapsed().as_secs_f32()
            );
            edges.push(Edge::Cancel);
        }
    }
    fn scan(&mut self) -> io::Result<()> {
        let mut paths = BTreeSet::new();
        for path in &self.allowlist {
            if !path.try_exists()? {
                continue;
            }
            let path = fs::canonicalize(path)?;
            if !event_node(&path) || !fs::metadata(&path)?.file_type().is_char_device() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "allowlisted keyboard resolves outside evdev",
                ));
            }
            // Only explicitly opted-in event nodes are inspected. Capability
            // discovery still occurs before opening the allowed evdev device.
            let name = path
                .file_name()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing event name"))?;
            let caps = fs::read_to_string(
                Path::new("/sys/class/input")
                    .join(name)
                    .join("device/capabilities/key"),
            )?;
            if advertised(&caps, F23)?
                || advertised(&caps, ASSISTANT)?
                || (self.fn_trigger && advertised(&caps, self.fn_key)?)
            {
                paths.insert(path);
            }
        }
        self.devices.retain(|path, _| paths.contains(path));
        for path in paths {
            if let std::collections::btree_map::Entry::Vacant(entry) = self.devices.entry(path)
                && let Some(device) =
                    Device::open(entry.key(), self.fn_trigger.then_some(self.fn_key))?
            {
                entry.insert(device);
            }
        }
        Ok(())
    }
    pub fn poll(&mut self) -> Vec<Edge> {
        let mut edges = Vec::new();
        if Instant::now() >= self.next_scan {
            self.next_scan = Instant::now() + RETRY;
            self.healthy = self.scan().is_ok();
            if !self.healthy {
                self.devices.clear();
            }
        }
        self.registration_ok = self
            .registration
            .update(
                None,
                self.eligible && self.healthy && !self.devices.is_empty(),
            )
            .is_ok();
        if self.capture.is_some() {
            let reason = if !self.eligible {
                Some("no eligible chat (voice target lost or sign-in modal)")
            } else if !self.healthy {
                Some("keyboard rescan failed")
            } else if self.devices.is_empty() {
                Some("no keyboard devices")
            } else if !self.registration_ok {
                Some("routing registration failed")
            } else if let Some((p, start, _)) = self.capture.as_ref() {
                if !self.devices.contains_key(p) {
                    Some("capturing keyboard disappeared")
                } else if start.elapsed() >= DEADLINE {
                    Some("hold exceeded the 120s deadline")
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(reason) = reason {
                self.cancel(reason, &mut edges);
            }
        } else if !self.ready() {
            self.cancel("not ready", &mut edges);
        }
        let paths: Vec<_> = self.devices.keys().cloned().collect();
        for path in paths {
            // Bound UI work even under an endlessly repeating device.
            for _ in 0..256 {
                let Some(device) = self.devices.get_mut(&path) else {
                    self.cancel("hotkey device disappeared", &mut edges);
                    break;
                };
                let event = match device.read() {
                    // SYN_DROPPED: the poll stalled (build load, reload) and
                    // key-repeat overflowed the buffer. Resync, never cancel.
                    Ok(Some(event)) if event.kind == 0 && event.code == 3 => {
                        let capturing = self.capture.as_ref().is_some_and(|(p, _, _)| p == &path);
                        match device.resync(self.fn_key) {
                            Ok((held, fn_held)) => {
                                if self
                                    .fn_hold
                                    .as_ref()
                                    .is_some_and(|hold| hold.path() == path)
                                {
                                    if !fn_held {
                                        if let Some(FnHold::Held(..)) = self.fn_hold.take() {
                                            edges.push(Edge::FnRelease);
                                        }
                                    } else if matches!(self.fn_hold, Some(FnHold::Armed(..))) {
                                        // A chord key may be among the dropped events.
                                        self.fn_hold = Some(FnHold::Spoiled(path.clone()));
                                    }
                                }
                                eprintln!(
                                    "global voice: keyboard events dropped (UI stalled); resynced, {}",
                                    match (capturing, held) {
                                        (true, true) => "hold continues",
                                        (true, false) => "key was released",
                                        _ => "no hold active",
                                    }
                                );
                                if capturing && !held {
                                    self.release(&mut edges);
                                }
                                continue;
                            }
                            Err(error) => {
                                self.devices.remove(&path);
                                self.healthy = false;
                                self.fn_cancel("keyboard resync failed", &mut edges);
                                self.cancel(
                                    &format!(
                                        "keyboard resync after dropped events failed: {error}"
                                    ),
                                    &mut edges,
                                );
                                break;
                            }
                        }
                    }
                    Ok(Some(event)) => event,
                    Ok(None) => break,
                    Err(error) => {
                        self.devices.remove(&path);
                        self.healthy = false;
                        self.fn_cancel("keyboard read failed", &mut edges);
                        self.cancel(&format!("keyboard read failed: {error}"), &mut edges);
                        break;
                    }
                };
                if self.fn_event(&path, event.kind, event.code, event.value, &mut edges) {
                    continue;
                }
                let Some(device) = self.devices.get_mut(&path) else {
                    break;
                };
                match device.decoder.event(event.kind, event.code, event.value) {
                    Some(edge @ (Edge::Press | Edge::Spawn))
                        if self.capture.is_none() && self.ready() =>
                    {
                        match self.registration.capture(
                            event.time.tv_sec as u64 * 1_000_000_000
                                + event.time.tv_usec as u64 * 1_000,
                        ) {
                            Ok(Some(lock)) => {
                                self.capture = Some((path.clone(), Instant::now(), Some(lock)));
                                edges.push(edge);
                            }
                            Ok(None) => {}
                            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                                self.pending = Some((
                                    path.clone(),
                                    event.time.tv_sec as u64 * 1_000_000_000
                                        + event.time.tv_usec as u64 * 1_000,
                                    edge,
                                ));
                            }
                            Err(_) => {
                                self.registration_ok = false;
                            }
                        }
                    }
                    Some(Edge::Release)
                        if self.capture.as_ref().is_some_and(|(p, _, _)| p == &path) =>
                    {
                        self.release(&mut edges)
                    }
                    _ => {}
                }
            }
        }
        // A short routing-lock collision must not lose a physical press. Drain
        // key-up first so a released key can never become a delayed capture.
        if let Some((path, stamp, edge)) = self.pending.take()
            && self.capture.is_none()
            && self.ready()
            && self
                .devices
                .get(&path)
                .is_some_and(|d| d.decoder.trigger.is_some())
        {
            match self.registration.capture(stamp) {
                Ok(Some(lock)) => {
                    self.capture = Some((path, Instant::now(), Some(lock)));
                    edges.push(edge);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.pending = Some((path, stamp, edge))
                }
                Err(_) => self.registration_ok = false,
                Ok(None) => {}
            }
        }
        // After draining, so a key-up during startup is already applied.
        self.adopt(&mut edges);
        self.fn_tick(&mut edges);
        edges
    }
}

#[cfg(test)]
mod tests;
