use super::{Agent, ContentBlock};

impl Agent {
    /// Internal continuation of an existing turn. This exact reminder is sent
    /// only by the F2 client after verifying the local daemon's History.
    pub const LOCAL_RESUME_REMINDER: &str = concat!(
        "<system-reminder>\n",
        "The user switched this interrupted serverless session to local execution. ",
        "Continue the user's latest request from the last unfinished step using the restored ",
        "conversation, tool results and todos. Do not ask for resubmission or stop to announce ",
        "the switch. Check what completed or is still running before acting. Never repeat ",
        "completed work or start duplicate background tasks. If a tool's outcome is uncertain, ",
        "verify its effects first. If you cannot verify a consequential action, ask before ",
        "retrying it. Finish and validate the remaining work.\n</system-reminder>"
    );

    /// A later window can acquire the lock after an earlier continuation has
    /// finished. Neither tool results nor synthetic user rows start a new request.
    /// Check this both before disconnecting the relay and before local inference.
    pub fn local_resume_prompt(messages: &[crate::session::StoredMessage]) -> Option<&str> {
        let start = messages
            .iter()
            .rposition(|message| {
                message.display_role == Some(crate::session::StoredDisplayRole::System)
                    && message.content.iter().any(|block| {
                        matches!(block, ContentBlock::Text { text, .. } if text == Self::LOCAL_RESUME_REMINDER)
                    })
            })
            .map_or(0, |i| i + 1);
        crate::session::last_user_prompt(&messages[start..])
    }
}
