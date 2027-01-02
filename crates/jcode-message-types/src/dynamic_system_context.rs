use super::{ContentBlock, Message, Role};

fn is_fresh_user_text_message(message: &Message) -> bool {
    if message.role != Role::User {
        return false;
    }

    let mut saw_user_text = false;
    for block in &message.content {
        match block {
            ContentBlock::Text { text, .. } => {
                let trimmed = text.trim();
                if !trimmed.is_empty() && !trimmed.starts_with("<system-reminder>") {
                    saw_user_text = true;
                }
            }
            ContentBlock::Image { .. } | ContentBlock::Video { .. } => {}
            _ => return false,
        }
    }

    saw_user_text
}

fn dynamic_system_context_message(system_dynamic: &str) -> Option<Message> {
    let trimmed = system_dynamic.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(Message::user(&format!(
        "<system-reminder>\n{}\n</system-reminder>",
        trimmed
    )))
}

/// Insert dynamic system context after the latest user turn or compaction boundary
/// without disturbing the stable cached history prefix or moving on tool rounds.
pub fn messages_with_dynamic_system_context(
    messages: &[Message],
    system_dynamic: &str,
) -> Vec<Message> {
    let Some(dynamic_message) = dynamic_system_context_message(system_dynamic) else {
        return messages.to_vec();
    };

    let mut out = messages.to_vec();
    let insert_at = out
        .iter()
        .rposition(|message| {
            is_fresh_user_text_message(message)
                || message
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::OpenAICompaction { .. }))
        })
        .map(|idx| idx + 1)
        .unwrap_or(0);
    out.insert(insert_at, dynamic_message);
    out
}
