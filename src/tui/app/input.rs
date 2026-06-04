//! Input handling helpers (stub - full impl in crates/carpai-cli)

pub(super) fn extract_input_shell_command(input: &str) -> Option<&str> {
    input.strip_prefix('!').map(|s| s.trim())
}
