//! Output helpers shared by the agent and terminal clients.
//!
//! Items are re-exported explicitly rather than with a glob so the crate
//! boundary stays visible in the API surface.

pub use jcode_core::output_style::{
    emoji_enabled, replace_emoji_with_ascii, set_emoji_enabled, terminal_text,
    terminal_text_with_emoji,
};

/// Human-readable `run` and `connect` only. Redirected output must retain its
/// existing diagnostics for scripts, not an ANSI-decorated replacement.
pub fn terminal_provider_block(
    reason: Option<&str>,
    message: &str,
    is_terminal: bool,
) -> Option<String> {
    use jcode_core::provider_block::ProviderBlock;
    if !is_terminal {
        return None;
    }
    let block = ProviderBlock::from_stop(reason, message)?;
    let heading = format!("{} {}", ProviderBlock::SYMBOL, ProviderBlock::TITLE);
    let heading = if jcode_env::var_os("NO_COLOR").is_none()
        && jcode_env::var_os("JCODE_NO_COLOR").is_none()
    {
        format!("\x1b[1;33m{heading}\x1b[0m")
    } else {
        heading
    };
    Some(format!("{heading}\n{}", block.detail()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plain_provider_blocks_are_terminal_only_and_never_print_raw_details() {
        let raw = "invalid_request (cyber_policy): private diagnostic";
        assert_eq!(terminal_provider_block(None, raw, false), None);
        assert_eq!(
            terminal_provider_block(None, "connection refused", true),
            None
        );
        assert_eq!(terminal_provider_block(Some("end_turn"), "", true), None);
        for (reason, body) in [(None, raw), (Some("refusal"), "private diagnostic")] {
            let text = terminal_provider_block(reason, body, true).unwrap();
            assert!(text.contains("⊘ Provider content block"));
            assert!(!text.contains("private"));
            assert_eq!(text.lines().count(), 2);
        }
    }
}
