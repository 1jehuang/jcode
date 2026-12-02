// Purpose: Coalesce model catalog refreshes with bounded backoff while a turn holds the agent.
use super::*;

/// A single coalesced refresh, with bounded polling while a turn holds the agent.
/// Keep retrying until idle rather than losing the last catalog update of a turn.
#[derive(Default)]
pub(super) struct ModelCatalogRetry {
    pub(super) deadline: Option<tokio::time::Instant>,
    pub(super) attempts: u32,
}

impl ModelCatalogRetry {
    pub(super) fn queue(&mut self) {
        self.deadline.get_or_insert_with(tokio::time::Instant::now);
    }

    pub(super) fn busy(&mut self) {
        let millis = 100u64 << self.attempts.min(4);
        self.attempts = self.attempts.saturating_add(1);
        self.deadline = Some(tokio::time::Instant::now() + Duration::from_millis(millis));
    }

    pub(super) fn complete(&mut self) {
        *self = Self::default();
    }
}
