//! Recovery for replayed thinking that Anthropic refuses to accept.
use jcode_provider_anthropic::{ApiMessage, is_rejected_thinking_error, remove_thinking};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// Signatures the API refused, shared by every request of a provider and its
/// forks. The saved transcript keeps the bad blocks, so without this each later
/// request would be rejected once more and lose its new, valid thinking too.
#[derive(Clone, Default)]
pub(super) struct RejectedThinking(Arc<Mutex<HashSet<String>>>);

impl RejectedThinking {
    /// Leave out blocks that were refused before.
    pub(super) fn omit(&self, messages: &mut [ApiMessage]) {
        let rejected = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if !rejected.is_empty() {
            remove_thinking(messages, |signature| rejected.contains(signature));
        }
    }

    /// After a rejection, drop all replayed thinking and remember it. The API
    /// names only the first bad block, and removing single blocks from between
    /// others invalidates the rest. Returns true when a retry can succeed.
    pub(super) fn recover(&self, error: &str, messages: &mut [ApiMessage]) -> bool {
        is_rejected_thinking_error(error)
            && remove_thinking(messages, |signature| {
                self.0
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(signature.to_owned());
                true
            })
    }
}
