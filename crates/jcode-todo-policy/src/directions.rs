//! Shared rules for turning in-scope future directions into pending todos.

pub const MAX_EXPANSIONS: u8 = 5;
// Recognize historical review messages as synthetic when reloading transcripts.
pub(crate) const REVIEW_NOTICE: &str = "Following up on related directions...";
pub(crate) const REVIEW_PREFIX: &str = "Review these related directions against the original user request. Use the todo tool's add field";
pub const WORK_BALANCE: &str = "Balance independent work between yourself and available swarm workers by estimated effort, not task count. Give each a distinct lane and keep dependent steps in order.";

pub fn key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
