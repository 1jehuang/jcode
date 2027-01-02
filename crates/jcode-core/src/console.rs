//! Console/terminal ANSI capability helpers.
//!
//! Rendering ANSI escapes before the console supports them shows literal
//! `←[90m` garbage on legacy Windows consoles (issue #498). These helpers let
//! early startup output decide whether color is safe, and opportunistically
//! enable VT processing the same way modern CLIs do.
//!
//! The [`emit_osc9_status`] helper centralises the OSC 9 escape format so every
//! caller (main TUI, permissions viewer, future status emitters) shares one
//! definition and cannot drift apart.
//!
//! Cross-reference: PR #1815 has a parallel ask_user-specific emitter in
//! `crates/jcode-tui/src/tui/app/decision_osc9.rs`. Consolidate these emitters
//! after both changes merge.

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
mod ansi_tests {
    use std::io::IsTerminal;

    #[test]
    fn ansi_support_matches_stderr_terminal_detection() {
        assert_eq!(
            super::stderr_supports_ansi(),
            std::io::stderr().is_terminal()
        );
    }
}

/// Emit an OSC 9 progress sequence carrying a `jcode:<state>` payload to stdout.
///
/// Terminal multiplexers and status-bar integrations (e.g. herdr) capture OSC 9
/// payloads as a structured side-channel that does not depend on screen-scraping.
/// The payload format is `jcode:<state>` so detection manifests can match on a
/// version-independent string.
///
/// This is the single source of truth for the escape format. Both the main jcode
/// TUI (`emit_agent_status_osc`) and the permissions viewer call it so the byte
/// sequence can never drift between emitters. Writing to stdout is best-effort:
/// if the terminal does not understand OSC 9 the bytes are silently ignored.
///
/// Returns the underlying `io::Error` instead of swallowing it, so callers that
/// want to log the failure (or run it through a swallowed-error-aware helper) can
/// do so; callers that want fire-and-forget can use [`emit_osc9_status_ignored`].
pub fn emit_osc9_status(state: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    write_osc9_status(&mut stdout, state)?;
    stdout.flush()
}

/// Write the `jcode:<state>` OSC 9 sequence to any writer.
///
/// Split out of [`emit_osc9_status`] so tests can assert the exact bytes the
/// emitter produces instead of rebuilding the escape string themselves, which
/// would keep passing even if the production selector changed.
fn write_osc9_status(writer: &mut impl std::io::Write, state: &str) -> std::io::Result<()> {
    let payload = format!("jcode:{state}");
    // OSC 9 ;<payload> BEL. crossterm has no built-in OSC 9 command, so write
    // the escape sequence directly.
    let osc = format!("\x1b]9;{payload}\x07");
    writer.write_all(osc.as_bytes())
}

/// OSC 9 in this process's terminal. Native iTerm2 shows a desktop
/// notification for every `ESC ] 9 ; text BEL`, so emitting the status
/// channel there would notify the user on every working/idle flip with
/// `jcode:idle`/`jcode:working` payloads, regardless of the turn-notification
/// setting. Restrict the channel to integrations that consume it (herdr),
/// which the user opted into by launching jcode from a herdr pane.
/// Best-effort and cheap: it runs on every redraw, so the env probe result
/// is cached in a `OnceLock` instead of hitting the environment each time.
pub fn osc9_status_channel_active() -> bool {
    static ACTIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ACTIVE.get_or_init(|| {
        // Same detection contract as the herdr reporter: HERDR_ENV=1 plus the
        // socket and pane coordinates. Only there is the side-channel consumed.
        let non_empty = |key: &str| match jcode_env::var(key) {
            Ok(value) if !value.trim().is_empty() => Some(value),
            _ => None,
        };
        non_empty("HERDR_ENV").as_deref() == Some("1")
            && non_empty("HERDR_SOCKET_PATH").is_some()
            && non_empty("HERDR_BIN_PATH").is_some()
            && non_empty("HERDR_PANE_ID").is_some()
    })
}

/// Emit an OSC 9 progress sequence and explicitly ignore any write error.
///
/// Stdout write failures are expected here (piped output, closed terminal) and
/// are safe to discard: the OSC payload is advisory status, not load-bearing
/// data. Using a named helper keeps the swallowed `Result` intentional and
/// documented, rather than scattered underscore-assign sites that look
/// accidental.
pub fn emit_osc9_status_ignored(state: &str) {
    let _ = emit_osc9_status(state);
}

#[cfg(windows)]
fn enable_stderr_vt_processing() -> bool {
    jcode_sys::windows::enable_stderr_vt_processing()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assert the exact bytes the emitter writes for a state, so a change to
    /// the production escape sequence fails here instead of silently passing.
    fn emitted_bytes(state: &str) -> Vec<u8> {
        let mut buffer = Vec::new();
        write_osc9_status(&mut buffer, state).expect("write osc9 status");
        buffer
    }

    #[test]
    fn osc9_payload_format() {
        // The exact byte sequence is part of herdr's detection contract, so lock
        // it down: ESC ] 9 ; jcode:<state> BEL.
        assert_eq!(
            emitted_bytes("working"),
            b"\x1b]9;jcode:working\x07".to_vec()
        );
    }

    #[test]
    fn osc9_state_variants_format() {
        for state in ["working", "idle", "blocked"] {
            assert_eq!(
                emitted_bytes(state),
                format!("\x1b]9;jcode:{state}\x07").into_bytes()
            );
        }
    }

    /// `emit_osc9_status_ignored` is the fire-and-forget wrapper: it must run
    /// without panicking for every known state, even when stdout is piped or
    /// captured (as it is under `cargo test`). The OSC 9 payload is advisory
    /// status, so any write error is silently discarded by design.
    #[test]
    fn osc9_status_ignored_does_not_panic() {
        for state in ["working", "idle", "blocked"] {
            emit_osc9_status_ignored(state);
        }
    }
}
