// Purpose: Carry known tool durations over to reloaded history messages by tool call id.
use super::*;

/// History pages do not carry tool durations, but the already-loaded tail
/// often learned them from live tool-finish events. Tool durations are part of
/// the message cache hash, so dropping them made every reloaded tool row look
/// changed: the prepend could not reuse the prepared tail and re-rendered the
/// whole transcript on the scroll frame (hundreds of ms on long sessions), and
/// the visible duration badges vanished. Restore them by tool call id.
pub(super) fn carry_over_tool_durations(
    previous: &[DisplayMessage],
    incoming: &mut [DisplayMessage],
) {
    let known: std::collections::HashMap<&str, f32> = previous
        .iter()
        .filter(|message| message.role == "tool")
        .filter_map(|message| {
            let tool = message.tool_data.as_ref()?;
            let seconds = message.duration_secs?;
            (!tool.id.is_empty()).then_some((tool.id.as_str(), seconds))
        })
        .collect();
    if known.is_empty() {
        return;
    }
    for message in incoming.iter_mut() {
        if message.role != "tool" || message.duration_secs.is_some() {
            continue;
        }
        if let Some(seconds) = message
            .tool_data
            .as_ref()
            .and_then(|tool| known.get(tool.id.as_str()))
        {
            message.duration_secs = Some(*seconds);
        }
    }
}
