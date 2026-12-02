// Purpose: Choose the display title for persisted session metadata by title and bookmark precedence.
//! Persisted title and bookmark display precedence.

use super::PersistedSessionMetadata;

impl PersistedSessionMetadata {
    pub(super) fn display_title(&self) -> Option<String> {
        self.custom_title
            .as_deref()
            .and_then(Self::normalized_title)
            // Bookmarks labelled before labels doubled as titles.
            .or_else(|| self.save_label())
            .or_else(|| self.todo_title.as_deref().and_then(Self::normalized_title))
            .or_else(|| self.title.as_deref().and_then(Self::normalized_title))
    }

    pub(super) fn save_label(&self) -> Option<String> {
        self.saved
            .then(|| self.save_label.as_deref().and_then(Self::normalized_title))
            .flatten()
    }

    pub(super) fn normalized_title(title: &str) -> Option<String> {
        let title = title.trim();
        (!title.is_empty()).then(|| title.to_string())
    }
}
