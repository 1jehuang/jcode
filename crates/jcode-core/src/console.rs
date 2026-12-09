//! Console/terminal ANSI capability helpers.
//!
//! Rendering ANSI escapes before the console supports them shows literal
//! `←[90m` garbage on legacy Windows consoles (issue #498). These helpers let
//! early startup output decide whether color is safe, and opportunistically
//! enable VT processing the same way modern CLIs do.

/// Best-effort: enable ANSI (virtual terminal processing) on the stderr
/// console, then report whether ANSI output is safe to emit.
///
/// On non-Windows this is true exactly when stderr is a terminal. On Windows
/// it attempts to switch the console to VT mode first (a no-op on Windows
/// Terminal and modern conhost, which already support it) and returns false
/// when the console cannot accept escape sequences, so callers can fall back
/// to plain text instead of printing escape garbage.
pub fn stderr_supports_ansi() -> bool {
    use std::io::IsTerminal;
    #[cfg(windows)]
    {
        std::io::stderr().is_terminal() && enable_stderr_vt_processing()
    }
    #[cfg(not(windows))]
    {
        std::io::stderr().is_terminal()
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use std::io::IsTerminal;

    #[test]
    fn ansi_support_matches_stderr_terminal_detection() {
        assert_eq!(
            super::stderr_supports_ansi(),
            std::io::stderr().is_terminal()
        );
    }
}

#[cfg(windows)]
fn enable_stderr_vt_processing() -> bool {
    jcode_sys::windows::enable_stderr_vt_processing()
}
