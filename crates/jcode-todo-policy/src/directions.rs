//! Requested and necessary work is already on the checklist. Prompt the model
//! to add and complete the related work within the user's scope.
use crate::{
    GATE_NAMED_TODO_LIMIT, IntentRelevance, TodoGoal, TodoItem, TodoPlan, goal_cannot_complete,
    is_incomplete_todo, todo_status_is_completed, wrap_auto_poke_reminder,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_EXPANSIONS: u8 = 5;
pub const REVIEW_NOTICE: &str = "Following up on related directions...";
// Shared with the original review prompt so saved reminders stay synthetic on reload.
pub(crate) const REVIEW_PREFIX: &str = "Review these related directions against the original user request. Use the todo tool's add field";
pub const WORK_BALANCE: &str = "Balance independent work between yourself and available swarm workers by estimated effort, not task count. Give each a distinct lane and keep dependent steps in order.";

pub fn key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Keep this independent of quality-gate retries. Adding an accepted direction
/// starts a new completion cycle, but must not replay the other suggestions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelatedReview {
    anchor: String,
    seen: BTreeSet<String>,
    rounds: u8,
}

impl RelatedReview {
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    pub fn take_prompt(
        &mut self,
        todos: &[TodoItem],
        plan: &TodoPlan,
        goals: &[TodoGoal],
    ) -> Option<String> {
        if plan.future_work.is_empty() || !todos.iter().any(|t| t.id == self.anchor) {
            *self = Self::default();
        }
        if plan.future_work.is_empty()
            || self.rounds >= MAX_EXPANSIONS
            || plan
                .future_work
                .iter()
                .any(|d| d.promoted_in >= Some(MAX_EXPANSIONS))
            || todos.iter().any(is_incomplete_todo)
            || goals.iter().any(|g| goal_cannot_complete(g).is_some())
        {
            return None;
        }
        let completed = todos.iter().find(|t| todo_status_is_completed(&t.status))?;
        let existing: BTreeSet<_> = todos.iter().map(|t| key(&t.content)).collect();
        let mut names = Vec::new();
        for direction in &plan.future_work {
            if direction.relevance != IntentRelevance::Related || direction.promoted_in.is_some() {
                continue;
            }
            let name = key(&direction.name);
            if !name.is_empty() && !existing.contains(&name) && self.seen.insert(name) {
                names.push(&direction.name);
                // Only mark names actually sent. Later batches can follow once
                // the current todos finish, within the same expansion budget.
                if names.len() == GATE_NAMED_TODO_LIMIT {
                    break;
                }
            }
        }
        if names.is_empty() {
            return None;
        }
        self.anchor.clone_from(&completed.id);
        self.rounds += 1;
        let mut body = format!(
            "{REVIEW_PREFIX} to add every unfinished, authorized item below that directly advances the request. Use the exact names as pending todos in the next phase, then complete and verify them all. Skip duplicates and new scope. Leave optional directions as notes. {WORK_BALANCE}"
        );
        for name in names {
            body.push_str(&format!("\n- [related] {}", serde_json::json!(name)));
        }
        Some(wrap_auto_poke_reminder(&body))
    }
}
