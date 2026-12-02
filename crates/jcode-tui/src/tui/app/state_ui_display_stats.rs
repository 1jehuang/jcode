// Purpose: Publish user image previews and maintain display message statistics.
use super::*;

impl App {
    /// Publish attachments immediately, without waiting for a history refresh.
    /// The user prompt must already have been echoed into the transcript.
    pub(in crate::tui::app) fn publish_user_image_previews(&mut self, images: &[(String, String)]) {
        let Some(ordinal) = self
            .display_messages
            .iter()
            .filter(|message| {
                message.effective_role() == "user"
                    && !crate::session::is_attached_image_label_text(&message.content)
            })
            .count()
            .checked_sub(1)
        else {
            return;
        };
        let anchor = Some(crate::session::RenderedImageAnchor::UserPrompt { ordinal });
        let previews = images
            .iter()
            .filter(|(media_type, data)| {
                !media_type.is_empty()
                    && !data.is_empty()
                    && !self.remote_side_pane_images.iter().any(|existing| {
                        existing.anchor == anchor
                            && existing.media_type == *media_type
                            && existing.data == *data
                    })
            })
            .map(|(media_type, data)| crate::session::RenderedImage {
                media_type: media_type.clone(),
                data: data.clone(),
                label: None,
                source: crate::session::RenderedImageSource::UserInput,
                anchor: anchor.clone(),
                history_message_index: None,
            })
            .collect();
        self.append_live_inline_images(previews);
    }

    pub(super) fn recompute_display_message_stats(&mut self) {
        self.display_edit_line_counts = self.display_messages.iter().fold((0, 0), |counts, msg| {
            let (added, removed) = super::super::terminal_title::edit_line_counts(msg);
            (counts.0 + added, counts.1 + removed)
        });
        self.display_user_message_count = self
            .display_messages
            .iter()
            .filter(|message| message.effective_role() == "user")
            .count();
        self.display_edit_tool_message_count = self
            .display_messages
            .iter()
            .filter(|message| Self::display_message_is_edit_tool(message))
            .count();
    }

    /// Whether a single display message counts as an edit-tool message for the
    /// incrementally-maintained `display_edit_tool_message_count`.
    pub(super) fn display_message_is_edit_tool(message: &DisplayMessage) -> bool {
        message
            .tool_data
            .as_ref()
            .map(|tool| tools_ui::is_edit_tool_name(&tool.name))
            .unwrap_or(false)
    }

    /// Fold a single message into the cached display-message counters with the
    /// given sign (+1 when added, -1 when removed). This keeps the counters
    /// O(1) per mutation instead of rescanning the whole transcript via
    /// `recompute_display_message_stats`, which made appending M messages one at
    /// a time cumulatively O(M^2).
    pub(in crate::tui::app) fn adjust_display_message_stats(
        &mut self,
        message: &DisplayMessage,
        added: bool,
    ) {
        let counts = super::super::terminal_title::edit_line_counts(message);
        let update = |total: usize, count: usize| {
            if added {
                total.saturating_add(count)
            } else {
                total.saturating_sub(count)
            }
        };
        self.display_edit_line_counts = (
            update(self.display_edit_line_counts.0, counts.0),
            update(self.display_edit_line_counts.1, counts.1),
        );
        let delta: isize = if added { 1 } else { -1 };
        if message.effective_role() == "user" {
            self.display_user_message_count =
                (self.display_user_message_count as isize + delta).max(0) as usize;
        }
        if Self::display_message_is_edit_tool(message) {
            self.display_edit_tool_message_count =
                (self.display_edit_tool_message_count as isize + delta).max(0) as usize;
        }
    }
}
