pub const QUIET_ENV: &str = "JCODE_QUIET";

pub fn set_quiet_enabled(enabled: bool) {
    if enabled {
        crate::env::set_var(QUIET_ENV, "1");
    } else {
        crate::env::remove_var(QUIET_ENV);
    }
}

pub fn quiet_enabled() -> bool {
    std::env::var(QUIET_ENV)
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// True while a full-screen TUI owns the terminal (raw mode on). Writing to
/// stderr then paints over the TUI outside ratatui's diff, leaving artifacts.
fn tui_owns_terminal() -> bool {
    crossterm::terminal::is_raw_mode_enabled().unwrap_or(false)
}

pub fn stderr_info(message: impl AsRef<str>) {
    if tui_owns_terminal() {
        crate::logging::info(message.as_ref());
        return;
    }
    if !quiet_enabled() {
        eprintln!("{}", crate::output_style::terminal_text(message.as_ref()));
    }
}

pub fn terminal_title(title: impl AsRef<str>) -> String {
    crate::output_style::terminal_text(title.as_ref()).into_owned()
}

pub fn stderr_blank_line() {
    if !quiet_enabled() && !tui_owns_terminal() {
        eprintln!();
    }
}
