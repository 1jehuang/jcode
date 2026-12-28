use super::{App, DisplayMessage};

pub(super) fn flush_stream(app: &mut App) {
    let ops = app.stream_buffer.flush();
    app.apply_stream_ops(ops);
    if !app.streaming.streaming_text.is_empty() {
        let duration = app.display_turn_duration_secs();
        let flushed = app.take_streaming_text();
        let flushed = app.collapse_reasoning_for_commit(flushed);
        if !flushed.trim().is_empty() {
            app.push_display_message(DisplayMessage {
                role: "assistant".to_string(),
                content: flushed,
                tool_calls: vec![],
                duration_secs: duration,
                title: None,
                tool_data: None,
            });
        }
        app.push_turn_footer(duration);
    }
}

pub(super) fn display_role(role: Option<String>, content: &str, client_ids: &[String]) -> String {
    // Older relays sometimes sent the provider's user role for worker reports.
    // A client can also paste a full report as genuine input.
    if matches!(role.as_deref(), None | Some("user"))
        && jcode_session_types::transcript::completion(content).is_some()
    {
        return if client_ids.is_empty() {
            "system"
        } else {
            "user"
        }
        .to_owned();
    }
    role.unwrap_or_else(|| {
        crate::message::legacy_display_role(content)
            .map_or("user", |role| role.as_str())
            .to_owned()
    })
}
