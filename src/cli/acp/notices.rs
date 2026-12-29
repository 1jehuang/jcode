//! ACP `notice` session updates for daemon notifications, such as background
//! task completions, that are neither agent messages nor tool calls.

use crate::protocol::NotificationType;

fn notification_sender(from_session: &str, from_name: Option<&str>) -> String {
    from_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| crate::id::extract_session_name(from_session).map(str::to_string))
        .unwrap_or_else(|| from_session.chars().take(8).collect())
}

/// Plain-text notice title derived from the notification scope or sender.
pub(super) fn notification_title(
    from_session: &str,
    from_name: Option<&str>,
    notification_type: &NotificationType,
) -> String {
    let sender = || notification_sender(from_session, from_name);
    match notification_type {
        NotificationType::FileConflict { path, .. } => format!("File conflict: {path}"),
        NotificationType::SharedContext { .. } => format!("Shared context from {}", sender()),
        NotificationType::Message { scope, channel, .. } => match scope.as_deref() {
            Some("background_task" | "background_activity") => "Background task".to_string(),
            Some("dm") | None => format!("Message from {}", sender()),
            Some("channel") => match channel.as_deref() {
                Some(channel) => format!("#{channel} message from {}", sender()),
                None => format!("Channel message from {}", sender()),
            },
            Some("broadcast") => format!("Broadcast from {}", sender()),
            Some(scope) => {
                let mut words = scope.replace('_', " ");
                if let Some(first) = words.get_mut(0..1) {
                    first.make_ascii_uppercase();
                }
                words
            }
        },
    }
}

/// Drop a leading `**<title>**` heading that only repeats the notice title.
/// The heading may stand alone on the first line or lead a detail line, as in
/// `**Background task** `id` · completed`. A different heading, such as
/// `**Background task stalled**`, is kept because it says more than the title.
pub(super) fn strip_repeated_heading<'a>(message: &'a str, title: &str) -> &'a str {
    let message = message.trim();
    let heading = format!("**{title}**");
    let Some(rest) = message.strip_prefix(heading.as_str()) else {
        return message;
    };
    match rest.chars().next() {
        None => "",
        Some('\n' | '\r') => rest.trim_start(),
        Some(' ' | '\t') => rest.trim_start_matches([' ', '\t']),
        Some(_) => message,
    }
}
