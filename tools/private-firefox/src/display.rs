//! A single, dedicated, authenticated Xvfb. The launcher owns isolation and
//! Firefox's lifetime. X properties alone are not an authentication boundary.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
use x11rb::connection::Connection;
use x11rb::protocol::{xproto::*, xtest::ConnectionExt as _};
use x11rb::reexports::x11rb_protocol::{parse_display::ConnectAddress, xauth::get_auth};
use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb::{CURRENT_TIME, NONE};
use xkeysym::key;

use crate::Input;
use crate::wire::{HEIGHT, WIDTH};
use zeroize::Zeroizing;

pub struct Snapshot {
    pub jpeg: Zeroizing<Vec<u8>>,
    pub pixels: [u8; 32],
    pub window: u32,
    pub sole_browser: bool,
}

pub(crate) struct Display {
    conn: RustConnection,
    root: Window,
    browser: Window,
    pid_atom: Atom,
    firefox_pid: u32,
    keys: HashMap<Keysym, (Keycode, bool)>,
}

// Don't let a missing cookie fall back to anonymous access, ~/.Xauthority,
// or a TCP connection (all possible with a default X11 connection).
#[allow(
    clippy::disallowed_methods,
    reason = "dedicated display must never inherit agent overlay values"
)]
fn private_connection() -> Result<RustConnection> {
    let display = std::env::var("DISPLAY")?;
    let number = display.strip_prefix(':').context("expected local Xvfb")?;
    ensure!(
        number.bytes().all(|b| b.is_ascii_digit()),
        "invalid display"
    );
    let number: u16 = number.parse()?;
    let authority = std::env::var_os("XAUTHORITY").context("missing X authority")?;
    ensure!(Path::new(&authority).is_absolute(), "invalid X authority");
    let socket = ConnectAddress::Socket(format!("/tmp/.X11-unix/X{number}"));
    let (stream, (family, address)) = DefaultStream::connect(&socket)?;
    let (name, cookie) = get_auth(family, &address, number)?.context("missing X cookie")?;
    ensure!(
        name == b"MIT-MAGIC-COOKIE-1" && cookie.len() == 16,
        "invalid X cookie"
    );
    Ok(RustConnection::connect_to_stream_with_auth_info(
        stream, 0, name, cookie,
    )?)
}

fn owned(conn: &RustConnection, window: Window, pid_atom: Atom, pid: u32) -> Result<bool> {
    let property = conn
        .get_property(false, window, pid_atom, AtomEnum::CARDINAL, 0, 1)?
        .reply()?;
    Ok(property.bytes_after == 0 && property.value32().and_then(|mut p| p.next()) == Some(pid))
}

impl Display {
    pub fn connect(firefox_pid: u32) -> Result<Self> {
        ensure!(firefox_pid != 0, "invalid Firefox PID");
        let conn = private_connection()?;
        let setup = conn.setup();
        let [screen] = setup.roots.as_slice() else {
            anyhow::bail!("expected one X screen")
        };
        let root = screen.root;
        // GetImage on this fixed Xvfb visual is BGRX, with no row padding.
        ensure!(
            (screen.width_in_pixels, screen.height_in_pixels) == (WIDTH, HEIGHT)
                && screen.root_depth == 24
                && setup.image_byte_order == ImageOrder::LSB_FIRST
                && setup
                    .pixmap_formats
                    .iter()
                    .any(|f| f.depth == 24 && f.bits_per_pixel == 32)
                && screen
                    .allowed_depths
                    .iter()
                    .flat_map(|d| &d.visuals)
                    .any(|v| {
                        v.visual_id == screen.root_visual
                            && v.class == VisualClass::TRUE_COLOR
                            && (v.red_mask, v.green_mask, v.blue_mask) == (0xff0000, 0xff00, 0xff)
                    }),
            "unexpected Xvfb screen"
        );
        conn.xtest_get_version(2, 2)?.reply()?;
        let first = setup.min_keycode;
        let last = setup.max_keycode;
        ensure!(first >= 8 && first <= last, "invalid X keycode range");
        let mapping = conn
            .get_keyboard_mapping(first, last - first + 1)?
            .reply()?;
        let stride = usize::from(mapping.keysyms_per_keycode);
        ensure!(stride >= 2, "unsupported keyboard layout");
        // Only the unmodified and Shift levels of the private Xvfb keymap.
        let mut keys = HashMap::new();
        for (code, row) in (first..=last).zip(mapping.keysyms.chunks_exact(stride)) {
            keys.entry(row[0]).or_insert((code, false));
            keys.entry(row[1]).or_insert((code, true));
        }
        ensure!(
            (32..=126).all(|k| keys.contains_key(&k))
                && matches!(keys.get(&key::Shift_L), Some((_, false))),
            "incomplete keyboard layout"
        );

        let pid_atom = conn.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
        let deadline = Instant::now() + Duration::from_secs(8);
        let browser = 'wait: loop {
            for w in conn.query_tree(root)?.reply()?.children {
                // Transient startup windows can vanish between these requests.
                let Ok(attrs) = conn.get_window_attributes(w)?.reply() else {
                    continue;
                };
                if attrs.map_state != MapState::VIEWABLE || attrs.override_redirect {
                    continue;
                }
                let Ok(size) = conn.get_geometry(w)?.reply() else {
                    continue;
                };
                if size.width >= WIDTH
                    && size.height >= HEIGHT
                    && owned(&conn, w, pid_atom, firefox_pid)?
                {
                    break 'wait w;
                }
            }
            ensure!(Instant::now() < deadline, "Firefox did not map its window");
            std::thread::sleep(Duration::from_millis(50));
        };
        // No window manager. Never steal focus back later to deliver a command.
        conn.set_input_focus(InputFocus::NONE, browser, CURRENT_TIME)?
            .check()?;
        let display = Self {
            conn,
            root,
            browser,
            pid_atom,
            firefox_pid,
            keys,
        };
        ensure!(display.focused_window()? == browser, "Firefox not focused");
        Ok(display)
    }

    // Keep another X client from changing the target between validation and
    // capture/injection. No waiting on Firefox, encoding or network I/O here.
    fn with_windows<T>(&self, f: impl FnOnce(Window, &[Window]) -> Result<T>) -> Result<T> {
        self.conn.grab_server()?.check()?;
        let result = (|| {
            let focus = self.conn.get_input_focus()?.reply()?.focus;
            let mut windows = Vec::new();
            for w in self.conn.query_tree(self.root)?.reply()?.children {
                let attrs = self.conn.get_window_attributes(w)?.reply()?;
                if attrs.map_state == MapState::VIEWABLE {
                    ensure!(
                        owned(&self.conn, w, self.pid_atom, self.firefox_pid)?,
                        "foreign X window"
                    );
                    windows.push(w);
                }
            }
            ensure!(
                windows.contains(&self.browser) && windows.contains(&focus),
                "Firefox lost focus"
            );
            f(focus, &windows)
        })();
        self.conn.ungrab_server()?.check()?;
        result
    }

    pub fn focused_window(&self) -> Result<u32> {
        self.with_windows(|focus, _| Ok(focus))
    }

    /// Caller holds the private X server grab. No image is written to disk.
    fn pixels(&self) -> Result<Zeroizing<Vec<u8>>> {
        let frame = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                0,
                0,
                WIDTH,
                HEIGHT,
                u32::MAX,
            )?
            .reply()?;
        ensure!(
            frame.depth == 24 && frame.data.len() == usize::from(WIDTH) * usize::from(HEIGHT) * 4,
            "invalid frame"
        );
        Ok(Zeroizing::new(frame.data))
    }

    fn sole_browser(&self, focus: Window, windows: &[Window]) -> bool {
        focus == self.browser && windows.len() == 1
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let (window, sole_browser, frame) = self.with_windows(|focus, windows| {
            Ok((focus, self.sole_browser(focus, windows), self.pixels()?))
        })?;
        let pixels = crate::transport::digest(&frame);
        let mut rgb = Zeroizing::new(Vec::with_capacity(
            usize::from(WIDTH) * usize::from(HEIGHT) * 3,
        ));
        for &[blue, green, red, _] in frame.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[red, green, blue]);
        }
        let mut jpeg = Zeroizing::new(Vec::new());
        JpegEncoder::new_with_quality(&mut *jpeg, 85).encode(
            &rgb,
            WIDTH.into(),
            HEIGHT.into(),
            ExtendedColorType::Rgb8,
        )?;
        Ok(Snapshot {
            window,
            sole_browser,
            pixels,
            jpeg,
        })
    }

    pub fn shortcut_matches(&self, window: u32, pixels: [u8; 32]) -> Result<bool> {
        self.with_windows(|focus, windows| {
            Ok(focus == window
                && self.sole_browser(focus, windows)
                && crate::transport::digest(&self.pixels()?) == pixels)
        })
    }

    /// Compare the original, lossless frame and send the approved event under
    /// the same server grab. Never replay input on an updated page or popup.
    pub fn input(&self, input: Input<'_>, window: u32, pixels: [u8; 32]) -> Result<bool> {
        self.with_windows(|focus, windows| {
            if window != focus || crate::transport::digest(&self.pixels()?) != pixels {
                return Ok(false);
            }
            let pointer = self.conn.query_pointer(self.root)?.reply()?;
            ensure!(
                pointer.mask == KeyButMask::default(),
                "unexpected held input"
            );
            if matches!(
                input,
                Input::Vault
                    | Input::Card
                    | Input::AssignCard
                    | Input::Identity
                    | Input::AssignIdentity
            ) && !self.sole_browser(focus, windows)
            {
                return Ok(false);
            }
            match input {
                Input::Tap(x, y) => self.pointer(windows, x, y, 1, 1),
                Input::Scroll(x, y, steps) => {
                    ensure!(matches!(steps, -8..=-1 | 1..=8), "invalid scroll");
                    self.pointer(
                        windows,
                        x,
                        y,
                        if steps < 0 { 4 } else { 5 },
                        steps.unsigned_abs(),
                    )
                }
                Input::Text(text) => {
                    ensure!(
                        (1..=128).contains(&text.len())
                            && text.bytes().all(|b| (32..=126).contains(&b)),
                        "invalid text"
                    );
                    self.type_ascii(text)
                }
                Input::Key(k) => self.chord(match k {
                    1 => &[key::BackSpace],
                    2 => &[key::Return],
                    3 => &[key::Tab],
                    4 => &[key::Escape],
                    5 => &[key::Alt_L, key::Left],
                    6 => &[key::Control_L, key::l],
                    7 => &[key::Control_L, key::a],
                    _ => anyhow::bail!("invalid key"),
                }),
                // Linux Firefox reserves Ctrl+Shift+Y for Downloads.
                Input::Vault => self.chord(&[key::Control_L, key::Shift_L, key::u]),
                Input::Identity | Input::AssignIdentity => {
                    self.chord(&[key::Control_L, key::Shift_L, key::_8])
                }
                Input::Card | Input::AssignCard => {
                    self.chord(&[key::Control_L, key::Shift_L, key::_7])
                }
            }?;
            Ok(true)
        })
    }

    fn pointer(&self, windows: &[Window], x: u16, y: u16, button: u8, count: u8) -> Result<()> {
        ensure!(x < WIDTH && y < HEIGHT, "invalid coordinates");
        self.conn
            .xtest_fake_input(
                MOTION_NOTIFY_EVENT,
                0,
                CURRENT_TIME,
                self.root,
                x as i16,
                y as i16,
                0,
            )?
            .check()?;
        let target = self.conn.query_pointer(self.root)?.reply()?;
        ensure!(
            windows.contains(&target.child)
                && (target.root_x, target.root_y) == (x as i16, y as i16),
            "invalid pointer target"
        );
        for _ in 0..count {
            self.stroke(BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, &[button])?;
        }
        Ok(())
    }

    fn type_ascii(&self, text: &str) -> Result<()> {
        for byte in text.bytes() {
            self.chord(&[u32::from(byte)])?;
        }
        Ok(())
    }

    fn chord(&self, symbols: &[Keysym]) -> Result<()> {
        let mut codes = Vec::with_capacity(3);
        for symbol in symbols {
            let &(code, shifted) = self.keys.get(symbol).context("missing keysym")?;
            if shifted {
                // Shift is implicit only when typing a printable character.
                ensure!(
                    symbols.len() == 1 && (32..=126).contains(symbol),
                    "unexpected modifier"
                );
                codes.push(self.keys.get(&key::Shift_L).context("missing shift")?.0);
            }
            codes.push(code);
        }
        self.stroke(KEY_PRESS_EVENT, KEY_RELEASE_EVENT, &codes)
    }

    fn stroke(&self, press: u8, release: u8, codes: &[u8]) -> Result<()> {
        // Queue all releases in reverse order before checking for server errors.
        let mut requests = Vec::with_capacity(codes.len() * 2);
        let presses = codes.iter().map(|&code| (press, code));
        let releases = codes.iter().rev().map(|&code| (release, code));
        for (kind, code) in presses.chain(releases) {
            requests.push(
                self.conn
                    .xtest_fake_input(kind, code, CURRENT_TIME, NONE, 0, 0, 0)?,
            );
        }
        for request in requests {
            request.check()?;
        }
        Ok(())
    }
}
