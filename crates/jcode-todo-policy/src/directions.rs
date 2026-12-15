//! Turn-end review of adjacent work. Requested and necessary work is already
//! on the checklist. A related suggestion still needs a scope decision.
use crate::{
    GATE_NAMED_TODO_LIMIT, IntentRelevance, TodoGoal, TodoItem, TodoPlan, goal_cannot_complete,
    is_incomplete_todo, todo_status_is_completed, wrap_auto_poke_reminder,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_EXPANSIONS: u8 = 5;
pub const REVIEW_NOTICE: &str = "Reviewing related directions for the todo list...";
pub(crate) const REVIEW_PROMPT: &str = "Review these related directions against the original user request. Use the todo tool's add field for unfinished, authorized actions that directly advance it. Keep their names and continue the work. Skip duplicates, optional extras and new scope.";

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
            }
        }
        if names.is_empty() {
            return None;
        }
        self.anchor.clone_from(&completed.id);
        self.rounds += 1;
        let mut body = REVIEW_PROMPT.to_owned();
        for name in names.iter().take(GATE_NAMED_TODO_LIMIT) {
            body.push_str(&format!("\n- [related] {}", serde_json::json!(name)));
        }
        if names.len() > GATE_NAMED_TODO_LIMIT {
            body.push_str(&format!(
                "\n- {} more related directions in plan.future_work",
                names.len() - GATE_NAMED_TODO_LIMIT
            ));
        }
        Some(wrap_auto_poke_reminder(&body))
    }
}
