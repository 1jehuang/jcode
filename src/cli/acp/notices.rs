//! ACP `notice` session updates for daemon notifications, such as background
//! task completions, that are neither agent messages nor tool calls.

use super::*;
use crate::protocol::NotificationType;

impl EventMapper {
    pub(super) fn map_notification(
        &mut self,
        from_session: &str,
        from_name: Option<&str>,
        notification_type: &NotificationType,
        message: &str,
    ) -> Vec<Value> {
        if message.trim().is_empty() {
            return Vec::new();
        }
        {
            // Progress updates are re-sent unchanged; one notice per change.
            let mut activity = self
                .activity
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if activity.last_notification.as_deref() == Some(message) {
                return Vec::new();
            }
            activity.last_notification = Some(message.to_string());
        }
        let title = notification_title(from_session, from_name, notification_type);
        let body = strip_repeated_heading(message, &title);
        if !self.client.notices {
            return vec![agent_message_chunk(if body.is_empty() {
                format!("\n[Jcode: {title}]\n")
            } else {
                format!("\n[Jcode: {title}] {body}\n")
            })];
        }
        let mut notice = json!({
            "sessionUpdate": "notice",
            "severity": "info",
            "title": title,
        });
        // Notice text is plain text; markdown markers would show verbatim.
        let description = markdown_to_plain_text(body);
        if !description.is_empty() {
            notice["description"] = json!(description);
        }
        vec![notice]
    }
}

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

/// Render notification markdown as the plain text ACP notice descriptions
/// require. Fence lines are dropped but the fenced lines are kept verbatim;
/// inline code, emphasis and link markup are removed while their text stays.
pub(super) fn markdown_to_plain_text(markdown: &str) -> String {
    let mut lines = Vec::new();
    let mut fence: Option<String> = None;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if let Some(marker) = fence.as_deref() {
            if trimmed.starts_with(marker) && trimmed.trim_start_matches(marker).trim().is_empty() {
                fence = None;
            } else {
                lines.push(line.to_string());
            }
            continue;
        }
        if let Some(marker) = fence_marker(trimmed) {
            fence = Some(marker);
            continue;
        }
        lines.push(inline_plain_text(strip_heading_marker(line)));
    }
    let mut text = lines.join("\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    text.trim().to_string()
}

/// The opening run of a code fence (three or more backticks or tildes).
fn fence_marker(line: &str) -> Option<String> {
    let first = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = line.chars().take_while(|&c| c == first).count();
    (run >= 3).then(|| first.to_string().repeat(run))
}

fn strip_heading_marker(line: &str) -> &str {
    let trimmed = line.trim_start();
    let hashes = trimmed.chars().take_while(|&c| c == '#').count();
    match trimmed[hashes..].strip_prefix(' ') {
        Some(rest) if (1..=6).contains(&hashes) => rest,
        _ => line,
    }
}

fn inline_plain_text(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if chars.get(i + 1).is_some_and(char::is_ascii_punctuation) => {
                out.push(chars[i + 1]);
                i += 2;
            }
            '`' => {
                let run = chars[i..].iter().take_while(|&&c| c == '`').count();
                match find_closing_backticks(&chars, i + run, run) {
                    Some(end) => {
                        let code: String = chars[i + run..end].iter().collect();
                        out.push_str(code.trim());
                        i = end + run;
                    }
                    None => {
                        out.extend(&chars[i..i + run]);
                        i += run;
                    }
                }
            }
            '[' => match parse_link(&chars, i) {
                Some((label, next)) => {
                    out.push_str(&inline_plain_text(&label));
                    i = next;
                }
                None => {
                    out.push(c);
                    i += 1;
                }
            },
            '*' | '_' => {
                let run = chars[i..].iter().take_while(|&&d| d == c).count();
                let before = i.checked_sub(1).map(|j| chars[j]);
                let after = chars.get(i + run).copied();
                match (can_open(c, before, after))
                    .then(|| find_closing_emphasis(&chars, i + run, c, run))
                    .flatten()
                {
                    Some(end) => {
                        let inner: String = chars[i + run..end].iter().collect();
                        out.push_str(&inline_plain_text(&inner));
                        i = end + run;
                    }
                    None => {
                        out.extend(&chars[i..i + run]);
                        i += run;
                    }
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn find_closing_backticks(chars: &[char], from: usize, run: usize) -> Option<usize> {
    let mut j = from;
    while j < chars.len() {
        if chars[j] == '`' {
            let len = chars[j..].iter().take_while(|&&c| c == '`').count();
            if len == run {
                return Some(j);
            }
            j += len;
        } else {
            j += 1;
        }
    }
    None
}

/// `[label](target)` starting at `start`; returns the label and the index
/// just past the closing parenthesis.
fn parse_link(chars: &[char], start: usize) -> Option<(String, usize)> {
    let close = start + 1 + chars[start + 1..].iter().position(|&c| c == ']')?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let end = close + 2 + chars[close + 2..].iter().position(|&c| c == ')')?;
    Some((chars[start + 1..close].iter().collect(), end + 1))
}

/// The matching closing run for emphasis opened just before `from`.
fn find_closing_emphasis(chars: &[char], from: usize, marker: char, run: usize) -> Option<usize> {
    let mut j = from + 1;
    while j < chars.len() {
        if chars[j] != marker {
            j += 1;
            continue;
        }
        let len = chars[j..].iter().take_while(|&&c| c == marker).count();
        if len == run && can_close(marker, Some(chars[j - 1]), chars.get(j + len).copied()) {
            return Some(j);
        }
        j += len;
    }
    None
}

fn is_space(c: Option<char>) -> bool {
    c.is_none_or(char::is_whitespace)
}

fn is_word(c: Option<char>) -> bool {
    c.is_some_and(char::is_alphanumeric)
}

/// A `*`/`_` run opens emphasis when text follows it and it does not sit
/// inside a word. Underscores inside words, as in `task_id`, never do.
fn can_open(marker: char, before: Option<char>, after: Option<char>) -> bool {
    !is_space(after) && !(is_word(before) && (marker == '_' || is_word(after)))
}

fn can_close(marker: char, before: Option<char>, after: Option<char>) -> bool {
    !is_space(before) && !(is_word(after) && (marker == '_' || is_word(before)))
}
