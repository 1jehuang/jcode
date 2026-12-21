use super::DisplayMessage;

/// 1 = UI-only reconnect/reload notice, 2 = resume directive/summary.
pub(super) fn reload_notice_rank(message: &DisplayMessage) -> Option<u8> {
    if message.role != "system" || message.title.is_some() || !message.tool_calls.is_empty() {
        return None;
    }
    let content = message.content.as_str();
    if content.starts_with("✓ Reconnected successfully")
        || content.starts_with("Reload complete - continuing")
    {
        return Some(1);
    }
    let stripped = content.strip_prefix("[auto] ").unwrap_or(content);
    if content.starts_with("[auto] Your session was interrupted by a server reload")
        || stripped.starts_with("Reload succeeded (")
        || stripped.starts_with("Reload complete.")
    {
        return Some(2);
    }
    None
}

/// Extract the `Build: before → after` transition from a reload continuation
/// directive so the collapsed notice can still show the version change.
pub(super) fn reload_build_transition(content: &str) -> Option<(&str, &str)> {
    let line = content
        .lines()
        .find_map(|line| line.trim().strip_prefix("Build: "))?;
    let (before, after) = line.split_once(" → ")?;
    let after = after
        .split(". ")
        .next()
        .unwrap_or(after)
        .trim()
        .trim_end_matches('.');
    let before = before.trim();
    (!before.is_empty() && !after.is_empty()).then_some((before, after))
}
