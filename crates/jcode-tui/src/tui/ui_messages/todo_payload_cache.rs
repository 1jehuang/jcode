use super::*;

// One bounded snapshot. Blocker policy and spinner animation remain live.
// Long-lived plans can exceed 4 MiB. The entry is released on hibernation.
const MAX_CACHED_TODO_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(super) struct TodoPayloadCache {
    pub(super) entry: Option<(String, Option<std::sync::Arc<TodoCardPayload>>)>,
    pub(super) pinned: Option<pinned_card::PinnedCard>,
}

impl TodoPayloadCache {
    pub(super) fn get(&mut self, content: &str) -> Option<std::sync::Arc<TodoCardPayload>> {
        if let Some((source, parsed)) = &self.entry
            && source == content
        {
            return parsed.clone();
        }
        self.pinned = None;
        let parsed = TodoCardPayload::parse(content).map(std::sync::Arc::new);
        self.entry = (content.len() <= MAX_CACHED_TODO_PAYLOAD_BYTES)
            .then(|| (content.to_owned(), parsed.clone()));
        parsed
    }
}

thread_local! {
    pub(super) static TODO_PAYLOAD_CACHE: std::cell::RefCell<TodoPayloadCache> =
        std::cell::RefCell::new(TodoPayloadCache::default());
}

pub(super) fn cached_todo_payload(content: &str) -> Option<std::sync::Arc<TodoCardPayload>> {
    TODO_PAYLOAD_CACHE.with_borrow_mut(|cache| cache.get(content))
}

pub(in crate::tui::ui) fn clear_todo_payload_cache() {
    TODO_PAYLOAD_CACHE.with_borrow_mut(|cache| *cache = TodoPayloadCache::default());
}

#[cfg(test)]
#[path = "todo_payload_cache_tests.rs"]
mod todo_payload_cache_tests;

pub(crate) fn todo_payload_counts(content: &str) -> Option<(usize, usize)> {
    cached_todo_payload(content).map(|payload| todo_counts(&payload))
}

pub(super) fn todo_counts(payload: &TodoCardPayload) -> (usize, usize) {
    let done = payload
        .todos
        .iter()
        .filter(|todo| todo.status == "completed")
        .count();
    (done, payload.todos.len())
}
