//! Request-only screenshot compaction. The saved transcript has its own, much
//! larger storage budget and may contain user attachments we must not erase.
use super::{ContentBlock, Message};
use crate::provider::image_clamp::{MANY_IMAGE_THRESHOLD, omit_oldest_images};
use jcode_compaction_core::{CHARS_PER_TOKEN, IMAGE_TOKEN_COST, PAYLOAD_IMAGE_CHAR_BUDGET};
use std::collections::VecDeque;

const OMITTED: &str =
    "[Older image omitted to keep the request small. Reopen the source if needed.]";

/// Replay the same eviction boundaries on resume. Trimming down to half the
/// exceeded limit in batches keeps the cached prefix stable between trims.
#[derive(Clone, Debug, Default)]
pub(crate) struct ImageWindow {
    sizes: VecDeque<usize>,
    bytes: usize,
    omitted: usize,
    // A new user attachment set (or a single oversized tool screenshot) is
    // still needed on first dispatch, even if it cannot fit in replay history.
    protected: usize,
}

impl ImageWindow {
    pub(crate) fn append(&mut self, blocks: &[ContentBlock]) {
        let before = self.omitted + self.sizes.len();
        for block in blocks {
            let ContentBlock::Image { data, .. } = block else {
                continue;
            };
            self.sizes.push_back(data.len());
            self.bytes += data.len();
            let over_count = self.sizes.len() > MANY_IMAGE_THRESHOLD;
            let over_bytes = self.bytes > PAYLOAD_IMAGE_CHAR_BUDGET;
            // Trim in batches but don't evict the newest image merely to
            // reach the lower target if it fits the full budget on its own.
            while (self.sizes.len() > 1 || self.bytes > PAYLOAD_IMAGE_CHAR_BUDGET)
                && ((over_count && self.sizes.len() > MANY_IMAGE_THRESHOLD / 2)
                    || (over_bytes && self.bytes > PAYLOAD_IMAGE_CHAR_BUDGET / 2))
                && let Some(oldest) = self.sizes.pop_front()
            {
                self.bytes -= oldest;
                self.omitted += 1;
            }
        }

        // Do not silently drop part of a user's new comparison/attachment set.
        // Once answered, those images become ordinary history. A transient
        // system reminder after the prompt is not an answer.
        if self.protected != 0
            && matches!(blocks, [ContentBlock::Text { text, .. }]
            if text.trim_start().starts_with("<system-reminder>"))
        {
            return;
        }
        self.protected = self.omitted.saturating_sub(before);
        if self.protected > 0
            && blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
        {
            self.protected = usize::from(self.sizes.is_empty());
        }
    }

    pub(crate) fn omitted_chars(&self) -> usize {
        // A folded tool note may also need a newline.
        (self.omitted - self.protected) * (IMAGE_TOKEN_COST * CHARS_PER_TOKEN - OMITTED.len() - 1)
    }

    fn scan(messages: &[Message]) -> Self {
        let mut window = Self::default();
        for message in messages {
            window.append(&message.content);
        }
        window
    }

    /// Summary inputs are all historical. There is no new user prompt.
    pub(crate) fn compact_summary(messages: &mut [Message]) {
        let window = Self::scan(messages);
        omit_oldest_images(messages, window.omitted, |_| OMITTED.to_owned());
    }
}

/// Apply only to a provider request snapshot, never to stored messages.
pub fn compact_request_images(messages: &mut [Message]) {
    let window = ImageWindow::scan(messages);
    omit_oldest_images(messages, window.omitted - window.protected, |_| {
        OMITTED.to_owned()
    });
}
