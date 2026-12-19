use super::{ContentBlock, Message, content_char_count};
use crate::provider::image_clamp::ImageWindow;

/// Rolling character-count estimate for the active (non-compacted) message
/// suffix.
///
/// Token estimation needs the size of the live message tail without rescanning
/// the entire history on every call, so this caches that sum next to a dirty
/// flag. The value and the flag must always move together: previously they were
/// two independent `CompactionManager` fields, and a code path that updated one
/// without the other silently corrupted token accounting. Keeping the raw
/// fields private and forcing every mutation through these named operations
/// makes that class of bug unrepresentable.
#[derive(Debug, Clone, Default)]
pub(super) struct ActiveCharEstimate {
    chars: usize,
    images: ImageWindow,
    dirty: bool,
}

impl ActiveCharEstimate {
    /// The currently cached character count. Only trustworthy when not dirty;
    /// readers must consult [`Self::is_dirty`] (and any external invariants)
    /// before relying on it.
    pub(super) fn value(&self) -> usize {
        self.chars.saturating_sub(self.images.omitted_chars())
    }

    /// Whether the cached value is stale and must be recomputed from history.
    pub(super) fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Mark the cached value stale so the next read recomputes from history.
    pub(super) fn invalidate(&mut self) {
        self.dirty = true;
    }

    /// Rebuild from the active suffix only. A checkpoint resets the image window.
    pub(super) fn from_messages(messages: &[Message]) -> Self {
        Self::from_contents(messages.iter().map(|m| m.content.as_slice()))
    }

    pub(super) fn from_contents<'a>(contents: impl Iterator<Item = &'a [ContentBlock]>) -> Self {
        let mut estimate = Self::default();
        for blocks in contents {
            estimate.append(blocks);
        }
        estimate
    }

    /// A known append cannot make an unknown prefix trustworthy.
    pub(super) fn append(&mut self, blocks: &[ContentBlock]) {
        self.chars = self.chars.saturating_add(content_char_count(blocks));
        self.images.append(blocks);
    }

    /// Reset to zero after a restore/clamp. Stays dirty when there may be active
    /// messages whose characters have not been measured yet.
    pub(super) fn reset_pending(&mut self, maybe_has_active: bool) {
        *self = Self::default();
        self.dirty = maybe_has_active;
    }
}
