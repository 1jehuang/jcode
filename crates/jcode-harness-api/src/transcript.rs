//! The same display semantics for history, cached sync windows and SDK clients.
//! A provider's `user` role alone is not evidence that a person sent a message.
pub use jcode_session_types::transcript::{Delivery, delivery, is_human};

/// Repair untyped historical envelopes only. The wire role always takes
/// precedence for assistant output, tool results and explicitly typed notices.
pub fn history_role<'a>(role: &'a str, text: &str) -> &'a str {
    if role != "user" {
        return role;
    }
    if let Some(kind) = jcode_session_types::transcript::legacy_display_role(text) {
        return kind.as_str();
    }
    if text.trim_start().starts_with("<system-reminder>")
        || jcode_todo_policy::is_auto_poke_message(text)
    {
        return "system";
    }
    role
}

/// Machine injections never consume the client's queue. Older servers didn't
/// send a role for ordinary human input.
pub fn confirms_input(display_role: Option<&str>) -> bool {
    display_role.is_none_or(is_human)
}

/// A voice prompt retains the original wrapper for the model only. Remove
/// trailing model instructions before comparing an echo or making a preview.
pub fn user_prompt_text(text: &str) -> Option<&str> {
    let text = match text.split_once("<system-reminder>") {
        Some((prefix, _)) if prefix.trim().is_empty() => return None,
        Some((prefix, _)) => prefix.trim_end(),
        None => text,
    };
    if let Some(voice) = text
        .trim()
        .strip_prefix(jcode_session_types::TRANSCRIPTION_OPEN)
        .and_then(|s| s.strip_suffix(jcode_session_types::TRANSCRIPTION_CLOSE))
    {
        return Some(voice.trim());
    }
    is_human(history_role("user", text)).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transcript_display_provenance_matches_gateway_and_legacy() {
        let report = "Agent Release checks completed their work.

Final response:
All tests passed";
        assert_eq!(history_role("user", report), "system");
        assert_eq!(history_role("assistant", report), "assistant");
        assert_eq!(history_role("tool", report), "tool");
        assert_eq!(history_role("jarvis_user", report), "jarvis_user");
        assert!(user_prompt_text(report).is_none());
        assert_eq!(
            user_prompt_text(
                "<transcription>
Check it
</transcription>
<system-reminder>model only"
            ),
            Some("Check it")
        );
        assert!(confirms_input(None));
        assert!(confirms_input(Some("jarvis_user")));
        for role in [
            "system",
            "file_activity",
            "background_task",
            "swarm",
            "future_event",
        ] {
            assert!(!confirms_input(Some(role)));
        }
    }
}
