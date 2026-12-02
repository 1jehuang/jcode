// Purpose: Merge, prune and annotate todo goals when the todo tool updates a plan.
use super::*;

pub(super) fn clear_resumed_goal_cannot_complete(
    goals: &mut [TodoGoal],
    incoming_goals: Option<&[TodoGoal]>,
    previous: &[TodoItem],
    todos: &[TodoItem],
) {
    let mut explicitly_declared: std::collections::HashSet<Option<String>> =
        std::collections::HashSet::new();
    if let Some(incoming) = incoming_goals {
        for goal in incoming {
            if goal
                .cannot_complete
                .as_deref()
                .is_some_and(|reason| !reason.trim().is_empty())
            {
                explicitly_declared.insert(goal_group_key(goal.group.as_deref()));
            }
        }
    }
    let mut resumed_groups: std::collections::HashSet<Option<String>> =
        std::collections::HashSet::new();
    for todo in todos {
        if !crate::todo::is_incomplete_todo(todo) {
            continue;
        }
        let previous_item = previous.iter().find(|old| old.id == todo.id);
        let resumed = match previous_item {
            None => true,
            Some(old) => {
                old != todo
                    && (todo.status == "in_progress" || !crate::todo::is_incomplete_todo(old))
            }
        };
        if resumed {
            resumed_groups.insert(goal_group_key(todo.group.as_deref()));
        }
    }
    for goal in goals {
        let key = goal_group_key(goal.group.as_deref());
        if resumed_groups.contains(&key) && !explicitly_declared.contains(&key) {
            goal.cannot_complete = None;
        }
    }
}

/// Merge incoming goal assessments with the stored ones.
///
/// Incoming goals win per group key; stored goals for groups the write does
/// not mention are retained (a todo update should not silently discard goal
/// assessments). Score histories are tool-maintained: whatever the model sends
/// for them is discarded in favor of the stored trail plus this write's
/// observation.
pub(super) fn merge_goals(stored: &[TodoGoal], incoming: Option<Vec<TodoGoal>>) -> Vec<TodoGoal> {
    let Some(incoming) = incoming else {
        return stored.to_vec();
    };
    let mut merged: Vec<TodoGoal> = Vec::new();
    for mut goal in incoming {
        goal.group = goal_group_key(goal.group.as_deref());
        let previous = stored
            .iter()
            .find(|prev| goal_group_key(prev.group.as_deref()) == goal.group);
        // Histories are maintained by the tool, never accepted from incoming writes.
        if let Some(previous) = previous {
            goal.closed_feedback_loop_history = previous.closed_feedback_loop_history.clone();
            goal.feedback_loop_relevance_history = previous.feedback_loop_relevance_history.clone();
            goal.feedback_loop_coverage_history = previous.feedback_loop_coverage_history.clone();
            goal.feedback_loop_traceability_history =
                previous.feedback_loop_traceability_history.clone();
            goal.delivery_state_history = previous.delivery_state_history.clone();
            goal.verification_state_history = previous.verification_state_history.clone();
        } else {
            goal.closed_feedback_loop_history.clear();
            goal.feedback_loop_relevance_history.clear();
            goal.feedback_loop_coverage_history.clear();
            goal.feedback_loop_traceability_history.clear();
            goal.delivery_state_history.clear();
            goal.verification_state_history.clear();
        }
        // Field-level merge, matching `merge_plan`: a write that revises one
        // assessment must not silently erase the others. Without this the
        // turn-end digest would read a stale `None` and re-raise a point the
        // agent had already resolved.
        if let Some(prev) = previous {
            if goal.closed_feedback_loop.is_none() {
                goal.closed_feedback_loop = prev.closed_feedback_loop;
            }
            if goal.verification_state.is_none() {
                goal.verification_state = prev.verification_state;
            }
            if goal.delivery_state.is_none() {
                goal.delivery_state = prev.delivery_state;
            }
            if goal.feedback_loop_relevance.is_none() {
                goal.feedback_loop_relevance = prev.feedback_loop_relevance;
            }
            if goal.feedback_loop_coverage.is_none() {
                goal.feedback_loop_coverage = prev.feedback_loop_coverage;
            }
            if goal.feedback_loop_traceability.is_none() {
                goal.feedback_loop_traceability = prev.feedback_loop_traceability;
            }
            if goal.difficulty.is_none() {
                goal.difficulty = prev.difficulty;
            }
            if goal.autonomy.is_none() {
                goal.autonomy = prev.autonomy;
            }
            if goal.iteration_maturity.is_none() {
                goal.iteration_maturity = prev.iteration_maturity;
            }
            if goal.feedback_loop.is_none() {
                goal.feedback_loop = prev.feedback_loop.clone();
            }
            if goal.stopping_evidence.is_none() {
                goal.stopping_evidence = prev.stopping_evidence.clone();
            }
            if goal.cannot_complete.is_none() {
                goal.cannot_complete = prev.cannot_complete.clone();
            }
        }
        // An empty reason is the documented way to resume a goal.
        goal.cannot_complete = goal
            .cannot_complete
            .take()
            .map(|reason| reason.trim().to_string())
            .filter(|reason| !reason.is_empty());
        record_score_observation(
            &mut goal.closed_feedback_loop_history,
            goal.closed_feedback_loop,
        );
        record_score_observation(
            &mut goal.feedback_loop_relevance_history,
            goal.feedback_loop_relevance,
        );
        record_score_observation(
            &mut goal.feedback_loop_coverage_history,
            goal.feedback_loop_coverage,
        );
        record_score_observation(
            &mut goal.feedback_loop_traceability_history,
            goal.feedback_loop_traceability,
        );
        record_score_observation(&mut goal.delivery_state_history, goal.delivery_state);
        record_score_observation(
            &mut goal.verification_state_history,
            goal.verification_state,
        );
        if let Some(slot) = merged
            .iter_mut()
            .find(|existing| existing.group == goal.group)
        {
            *slot = goal;
        } else {
            merged.push(goal);
        }
    }
    for prev in stored {
        let key = goal_group_key(prev.group.as_deref());
        if !merged.iter().any(|goal| goal.group == key) {
            merged.push(prev.clone());
        }
    }
    merged
}

/// Drop retained goals whose todo group no longer exists in `todos`.
///
/// `merge_goals` deliberately keeps goals a write does not mention, so a
/// goals-only or partial update cannot erase assessments. But when the agent
/// moves on to a new task and replaces the todo list wholesale, goals from the
/// finished task have no todos left to describe and were shown indefinitely in
/// the todos panel (issue #695). Goals whose group still has a todo, and the
/// ungrouped goal for a flat list, are always kept.
pub(super) fn prune_orphaned_goals(goals: Vec<TodoGoal>, todos: &[TodoItem]) -> Vec<TodoGoal> {
    if todos.is_empty() {
        return goals;
    }
    let live_groups: std::collections::HashSet<Option<String>> = todos
        .iter()
        .map(|todo| goal_group_key(todo.group.as_deref()))
        .collect();
    goals
        .into_iter()
        .filter(|goal| live_groups.contains(&goal_group_key(goal.group.as_deref())))
        .collect()
}

/// Explain a goal assessment that this write sent but `prune_orphaned_goals`
/// discards because no todo carries its group any more.
///
/// Without this the write returned normally, the assessment vanished, and the
/// agent kept resending it (field report: goals-only updates for a finished
/// group were "silently dropped").
pub(super) fn ignored_goal_groups_note(
    incoming: &[TodoGoal],
    todos: &[TodoItem],
) -> Option<String> {
    if todos.is_empty() {
        return None;
    }
    let live_groups: std::collections::HashSet<Option<String>> = todos
        .iter()
        .map(|todo| goal_group_key(todo.group.as_deref()))
        .collect();
    let mut ignored: Vec<String> = Vec::new();
    for goal in incoming {
        let key = goal_group_key(goal.group.as_deref());
        if live_groups.contains(&key) {
            continue;
        }
        let label = match key {
            Some(group) => format!("\"{group}\""),
            None => "(ungrouped)".to_string(),
        };
        if !ignored.contains(&label) {
            ignored.push(label);
        }
    }
    if ignored.is_empty() {
        return None;
    }
    let mut live: Vec<String> = live_groups
        .into_iter()
        .map(|group| match group {
            Some(group) => format!("\"{group}\""),
            None => "(ungrouped)".to_string(),
        })
        .collect();
    live.sort();
    Some(format!(
        "Note: goal assessment ignored for {}: no todo is in that group, so it was not saved. Current groups: {}.",
        ignored.join(", "),
        live.join(", ")
    ))
}
