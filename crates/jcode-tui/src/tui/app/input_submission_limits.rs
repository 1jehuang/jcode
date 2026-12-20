use super::*;

impl App {
    /// Run before taking a draft: taking it records history, and busy clients
    /// can queue, steer or fork without going through ordinary submission.
    pub(in crate::tui::app) fn intercept_login_or_chat_key(&mut self) -> bool {
        if self.pending_login.is_some() {
            self.submit_input();
            return true;
        }
        let expanded;
        let text = if self.pasted_contents.is_empty() {
            &self.input
        } else {
            expanded = expand_paste_placeholders(self, &self.input);
            &expanded
        };
        let Some(warning) = crate::provider_catalog::chat_key_warning(text) else {
            return false;
        };
        self.reject_chat_key(warning);
        true
    }

    pub(super) fn reject_chat_key(&mut self, warning: &'static str) {
        self.input.clear();
        self.pasted_contents.clear();
        self.cursor_pos = 0;
        self.clear_input_undo_history();
        self.reset_tab_completion();
        self.sync_model_picker_preview_from_input();
        self.push_display_message(DisplayMessage::system(warning));
        self.set_status_notice("Key not sent to a model");
    }
}

pub(super) fn merge_turn_reminders(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{}\n\n{}", a, b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub(super) fn oversized_message_notice(size: usize) -> String {
    format!(
        "Message is too large to send ({} bytes). Save it as a file or attach it instead. Your input was preserved.",
        crate::util::format_number(size)
    )
}

pub(super) fn input_exceeds_submit_limit(input: &str) -> Option<String> {
    let size = input.len();
    (size > MAX_SUBMITTED_TEXT_BYTES).then(|| oversized_message_notice(size))
}
