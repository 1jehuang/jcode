//! Console-mode ownership for the interactive TUI.
//!
//! Crossterm 0.29's Windows mouse commands are destructive: `enable_mouse_capture`
//! replaces the *entire* stdin console mode with `0x0098`
//! (`ENABLE_MOUSE_INPUT | ENABLE_WINDOW_INPUT | ENABLE_EXTENDED_FLAGS`), which
//! clears `ENABLE_VIRTUAL_TERMINAL_INPUT` (0x0200) and every other bit the host
//! set, and `disable_mouse_capture` restores a mode captured once at the first
//! enable, possibly long before raw mode or VT input were turned on. After either
//! call the console silently falls back to Win32 `KEY_EVENT` records: terminal
//! replies (the periodic OSC 11 background query, focus reports) and arrow keys
//! then arrive as raw bytes that ConPTY echoes as `^[` / `^[[A` in the cooked
//! input line instead of reaching crossterm's parser.
//!
//! This module owns the Windows stdin console mode bit-by-bit instead:
//!
//! * raw mode clears the cooked bits (`ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT |
//!   ENABLE_PROCESSED_INPUT`) in place, exactly like crossterm.
//! * VT input is set together with raw mode and re-asserted after every
//!   operation that could have disturbed the mode.
//! * mouse capture toggles only the `ENABLE_MOUSE_INPUT` bit in place.
//!
//! Unix terminals have a single termios mode and none of these hazards, so the
//! helpers delegate to crossterm there.

use std::io::{self, Write};

/// Bits that define cooked (line-buffered, echoed) input. Raw mode clears them;
/// restoring cooked mode sets them. Mirrors crossterm's `NOT_RAW_MODE_MASK`.
const NOT_RAW_MODE_MASK: u32 = 0x0002 | 0x0004 | 0x0001; // LINE | ECHO | PROCESSED
const ENABLE_MOUSE_INPUT: u32 = 0x0010;
#[cfg(windows)]
const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = jcode_sys::windows::ENABLE_VIRTUAL_TERMINAL_INPUT;

/// SGR (1006) VT mouse tracking, enable side. urxvt mode 1015 is deliberately
/// excluded (and explicitly cleared): ConPTY cannot translate its reports back
/// into Win32 events, so they leak into the prompt as literal text. See
/// `sync_windows_vt_mouse_capture` in `src/cli/terminal.rs`.
#[cfg(windows)]
const WINDOWS_VT_MOUSE_ENABLE: &[u8] = b"\x1b[?1015l\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h";
#[cfg(windows)]
const WINDOWS_VT_MOUSE_DISABLE: &[u8] = b"\x1b[?1006l\x1b[?1015l\x1b[?1003l\x1b[?1002l\x1b[?1000l";

/// Pure mode arithmetic for the TUI state. Kept separate from the FFI so the
/// bit-preservation guarantees are unit-testable on every platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ConsoleModeBits {
    /// Raw (uncooked) input: cooked bits cleared.
    pub raw: bool,
    /// `ENABLE_VIRTUAL_TERMINAL_INPUT` set.
    pub vt_input: bool,
    /// `ENABLE_MOUSE_INPUT` set.
    pub mouse: bool,
}

impl ConsoleModeBits {
    /// The mode crossterm's `enable_raw_mode` produces from `current`.
    pub(crate) fn raw_mode(current: u32) -> u32 {
        current & !NOT_RAW_MODE_MASK
    }

    /// The mode crossterm's `disable_raw_mode` produces from `current`.
    pub(crate) fn cooked_mode(current: u32) -> u32 {
        current | NOT_RAW_MODE_MASK
    }

    /// Raw mode with VT input on: crossterm's raw bits plus VT input, every
    /// other bit (window input, extended flags, quick-edit, ...) preserved.
    pub(crate) fn tui_mode(current: u32) -> u32 {
        Self::raw_mode(current) | ENABLE_VIRTUAL_TERMINAL_INPUT
    }

    /// TUI mode with mouse capture toggled in place.
    pub(crate) fn with_mouse(current: u32, enabled: bool) -> u32 {
        let base = Self::tui_mode(current);
        if enabled {
            base | ENABLE_MOUSE_INPUT
        } else {
            base & !ENABLE_MOUSE_INPUT
        }
    }

    /// Decode which of the tracked bits are present in `mode`.
    pub(crate) fn from_mode(mode: u32) -> Self {
        Self {
            raw: mode & NOT_RAW_MODE_MASK == 0,
            vt_input: mode & ENABLE_VIRTUAL_TERMINAL_INPUT != 0,
            mouse: mode & ENABLE_MOUSE_INPUT != 0,
        }
    }
}

#[cfg(windows)]
fn current_mode() -> Option<u32> {
    jcode_sys::windows::stdin_console_mode()
}

#[cfg(windows)]
fn set_mode(mode: u32) -> bool {
    jcode_sys::windows::set_stdin_console_mode(mode)
}

/// Apply `f` to the live stdin console mode. Returns the mode in effect
/// afterwards, or `None` when stdin is not a console.
#[cfg(windows)]
fn update_mode(f: impl FnOnce(u32) -> u32) -> Option<u32> {
    let current = current_mode()?;
    let next = f(current);
    if next != current && !set_mode(next) {
        return current_mode();
    }
    Some(next)
}

/// Whether stdin currently looks like TUI input: raw bits cleared and VT input
/// set. `None` on non-Windows or non-console stdin, where the question does
/// not apply or crossterm's own queries are authoritative.
pub fn windows_tui_input_active() -> Option<bool> {
    #[cfg(windows)]
    {
        current_mode().map(|mode| {
            let bits = ConsoleModeBits::from_mode(mode);
            bits.raw && bits.vt_input
        })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Re-assert VT input (and, when `raw` is set, the raw bits too) after any
/// operation that may have rewritten the console mode behind our back, such as
/// crossterm's mouse commands. No-op off Windows.
pub fn ensure_windows_vt_input(raw: bool) {
    #[cfg(windows)]
    {
        let _ = update_mode(|current| {
            if raw {
                ConsoleModeBits::tui_mode(current)
            } else {
                current | ENABLE_VIRTUAL_TERMINAL_INPUT
            }
        });
    }
    #[cfg(not(windows))]
    {
        let _ = raw;
    }
}

fn write_vt_mouse(sequence: &[u8]) -> io::Result<()> {
    let stdout = io::stdout();
    let mut stdout = stdout.lock();
    stdout.write_all(sequence)?;
    stdout.flush()
}

/// Enter raw mode. On Windows this also enables VT input in the same mode
/// write, so there is never a window where the console echoes escape bytes.
pub fn enable_raw_mode() -> io::Result<()> {
    #[cfg(windows)]
    {
        match update_mode(ConsoleModeBits::tui_mode) {
            Some(_) => Ok(()),
            None => crossterm::terminal::enable_raw_mode(),
        }
    }
    #[cfg(not(windows))]
    {
        crossterm::terminal::enable_raw_mode()
    }
}

/// Leave raw mode (restore cooked bits). Mouse bits are left as they are;
/// [`disable_mouse_capture`] clears them bit-wise on the way out.
pub fn disable_raw_mode() -> io::Result<()> {
    #[cfg(windows)]
    {
        match update_mode(ConsoleModeBits::cooked_mode) {
            Some(_) => Ok(()),
            None => crossterm::terminal::disable_raw_mode(),
        }
    }
    #[cfg(not(windows))]
    {
        crossterm::terminal::disable_raw_mode()
    }
}

/// Enable mouse capture. On Windows this toggles `ENABLE_MOUSE_INPUT` in place
/// (never crossterm's whole-mode replace) and emits the VT tracking modes
/// ConPTY hosts actually key off.
#[cfg(windows)]
pub fn enable_mouse_capture() -> io::Result<()> {
    let _ = update_mode(|current| ConsoleModeBits::with_mouse(current, true));
    write_vt_mouse(WINDOWS_VT_MOUSE_ENABLE)
}

/// Disable mouse capture, clearing only the mouse bit on Windows.
#[cfg(windows)]
pub fn disable_mouse_capture() -> io::Result<()> {
    let _ = update_mode(|current| ConsoleModeBits::with_mouse(current, false));
    write_vt_mouse(WINDOWS_VT_MOUSE_DISABLE)
}

/// Enable mouse capture. On Unix this is crossterm's VT sequence.
#[cfg(not(windows))]
pub fn enable_mouse_capture() -> io::Result<()> {
    crossterm::execute!(io::stdout(), crossterm::event::EnableMouseCapture)
}

/// Disable mouse capture. On Unix this is crossterm's VT sequence.
#[cfg(not(windows))]
pub fn disable_mouse_capture() -> io::Result<()> {
    crossterm::execute!(io::stdout(), crossterm::event::DisableMouseCapture)
}

/// Whether raw mode is on, read from the live console mode on Windows (the
/// source of truth crossterm's own query also reads, minus VT-input blindness).
pub fn is_raw_mode_enabled() -> io::Result<bool> {
    #[cfg(windows)]
    {
        match current_mode() {
            Some(mode) => Ok(ConsoleModeBits::from_mode(mode).raw),
            None => crossterm::terminal::is_raw_mode_enabled(),
        }
    }
    #[cfg(not(windows))]
    {
        crossterm::terminal::is_raw_mode_enabled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A realistic Windows Terminal stdin mode before jcode touches it:
    // processed + line + echo + window + extended + VT processing/input.
    const SHELL_MODE: u32 = 0x0001 | 0x0002 | 0x0004 | 0x0008 | 0x0080 | 0x0004 | 0x0200;

    #[test]
    fn raw_mode_clears_only_cooked_bits() {
        let mode = ConsoleModeBits::raw_mode(SHELL_MODE);
        assert_eq!(mode & NOT_RAW_MODE_MASK, 0);
        assert_eq!(mode & 0x0008, 0x0008, "window input preserved");
        assert_eq!(mode & 0x0080, 0x0080, "extended flags preserved");
    }

    #[test]
    fn tui_mode_is_raw_with_vt_input_and_preserves_everything_else() {
        // Even if the host never set VT input, the TUI mode must add it while
        // preserving every unrelated bit of the incoming mode.
        let bare = SHELL_MODE & !ENABLE_VIRTUAL_TERMINAL_INPUT;
        let mode = ConsoleModeBits::tui_mode(bare);
        let bits = ConsoleModeBits::from_mode(mode);
        assert!(bits.raw, "TUI mode must be raw: {mode:#x}");
        assert!(bits.vt_input, "TUI mode must enable VT input: {mode:#x}");
        assert_eq!(mode & 0x0008, bare & 0x0008);
        assert_eq!(mode & 0x0080, bare & 0x0080);
        assert_eq!(mode & 0x0004, 0, "quick-edit/echo bit stays cleared");
    }

    #[test]
    fn with_mouse_toggles_only_the_mouse_bit_in_place() {
        let tui = ConsoleModeBits::tui_mode(SHELL_MODE);
        let on = ConsoleModeBits::with_mouse(tui, true);
        assert!(ConsoleModeBits::from_mode(on).mouse);
        assert!(ConsoleModeBits::from_mode(on).vt_input);
        assert!(ConsoleModeBits::from_mode(on).raw);

        let off = ConsoleModeBits::with_mouse(on, false);
        assert!(!ConsoleModeBits::from_mode(off).mouse);
        assert_eq!(
            off, tui,
            "disabling mouse must return to the exact TUI mode"
        );
    }

    #[test]
    fn cooked_mode_restores_cooked_bits_without_touching_vt_input() {
        let tui = ConsoleModeBits::tui_mode(SHELL_MODE);
        let cooked = ConsoleModeBits::cooked_mode(tui);
        assert_eq!(cooked & NOT_RAW_MODE_MASK, NOT_RAW_MODE_MASK);
        assert_ne!(cooked & ENABLE_VIRTUAL_TERMINAL_INPUT, 0);
    }

    #[test]
    fn crossterm_mouse_replace_would_drop_vt_input_but_with_mouse_does_not() {
        // Regression shape of the reported bug: crossterm's Windows
        // `enable_mouse_capture` does `set_mode(0x0098)`, discarding VT input.
        // Our in-place toggle must keep VT input (and raw-ness) throughout.
        let tui = ConsoleModeBits::tui_mode(SHELL_MODE);
        let crossterm_replace = 0x0010 | 0x0080 | 0x0008; // ENABLE_MOUSE_MODE
        assert_eq!(
            ConsoleModeBits::from_mode(crossterm_replace).vt_input,
            false,
            "crossterm replace drops VT input (the bug)"
        );
        let ours = ConsoleModeBits::with_mouse(tui, true);
        let bits = ConsoleModeBits::from_mode(ours);
        assert!(bits.vt_input && bits.raw && bits.mouse);
    }

    #[test]
    fn windows_vt_mouse_sequences_request_sgr_only() {
        let enable = String::from_utf8_lossy(WINDOWS_VT_MOUSE_ENABLE);
        let disable = String::from_utf8_lossy(WINDOWS_VT_MOUSE_DISABLE);
        assert!(
            !enable.contains("?1015h"),
            "urxvt encoding leaks raw reports through ConPTY"
        );
        assert!(disable.contains("?1015l"), "still clear stale urxvt mode");
        for mode in ["1000", "1002", "1003", "1006"] {
            assert!(enable.contains(&format!("?{mode}h")), "enable {mode}");
            assert!(disable.contains(&format!("?{mode}l")), "disable {mode}");
        }
    }
}
