//! Review the outcome when the checklist closes, before committing the write.
use super::*;
use crate::todo::directions::{MAX_EXPANSIONS, WORK_BALANCE, key};
use crate::todo::{ConfidenceState, FutureDirection, is_incomplete_todo, todo_status_is_completed};
use std::collections::HashSet;

pub(super) const GUIDANCE: &str = "Required when completing the last todo. List concrete next steps against the original request ([] if none). Requested, necessary and related items automatically become pending todos. Use related only for authorized work that directly advances the request. Optional stays a note.";

pub(super) fn review(
    previous: &[TodoItem],
    todos: &mut Vec<TodoItem>,
    plan: &mut TodoPlan,
    goals: &[TodoGoal],
    directions: Option<Vec<FutureDirection>>,
) -> Result<Option<String>> {
    let prior: HashMap<_, _> = previous.iter().map(|t| (&t.id, t)).collect();
    if !todos.iter().any(|t| prior.contains_key(&t.id)) {
        // Clearing or replacing an entire plan starts a new review history.
        plan.future_work.clear();
    }
    let finished = todos.iter().any(|t| todo_status_is_completed(&t.status))
        && !todos.iter().any(is_incomplete_todo);
    if !finished {
        if directions.is_some_and(|items| !items.is_empty()) {
            bail!("send future_work when completing the last todo; use add for current work");
        }
        return Ok(None);
    }
    let Some(directions) = directions else {
        if todos.iter().any(|t| {
            todo_status_is_completed(&t.status)
                && prior
                    .get(&t.id)
                    .is_none_or(|old| !todo_status_is_completed(&old.status))
        }) {
            bail!(
                "Retry the completion with future_work: [{{\"name\":\"concrete next action\",\"relevance\":\"necessary\"}}]. {GUIDANCE}"
            );
        }
        return Ok(None);
    };
    if directions.is_empty() {
        return Ok(None);
    }

    let round = plan
        .future_work
        .iter()
        .filter_map(|d| d.promoted_in)
        .max()
        .unwrap_or(0);
    let stage = todos
        .iter()
        .filter_map(|t| t.stage)
        .max()
        .unwrap_or(0)
        .checked_add(1);
    let group = if todos.iter().all(|t| t.group == todos[0].group) {
        todos[0].group.clone()
    } else {
        Some("follow-through".to_string())
    };
    let blocked = goals
        .iter()
        .any(|g| g.group == group && crate::todo::goal_cannot_complete(g).is_some());
    let existing: HashSet<_> = todos
        .iter()
        .chain(previous)
        .map(|t| key(&t.content))
        .collect();
    let mut seen = HashSet::new();
    let mut promoted = Vec::new();
    let mut held = false;
    for mut direction in directions {
        direction.name = direction
            .name
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        direction.promoted_in = None; // never trust a model-supplied round
        let name = key(&direction.name);
        if name.is_empty() || !seen.insert(name.clone()) {
            bail!("future_work needs unique, nonempty direction names");
        }
        if existing.contains(&name) {
            // Neither completed nor deliberately cancelled work should recur.
            continue;
        }
        if let Some(index) = plan.future_work.iter().position(|d| key(&d.name) == name) {
            if plan.future_work[index].promoted_in.is_some() {
                continue;
            }
            plan.future_work.remove(index);
        }
        if direction.relevance.actionable() {
            if round >= MAX_EXPANSIONS || blocked {
                held = true;
            } else {
                direction.promoted_in = Some(round + 1);
                promoted.push(format!(
                    "- [{}] {}",
                    direction.relevance.as_str(),
                    direction.name
                ));
                todos.push(TodoItem {
                    id: format!("todo_{}", uuid::Uuid::new_v4().simple()),
                    content: direction.name.clone(),
                    status: "pending".into(),
                    priority: "high".into(),
                    confidence: Some(ConfidenceState::Plausible),
                    stage: Some(
                        stage
                            .ok_or_else(|| anyhow::anyhow!("no phase available for future_work"))?,
                    ),
                    group: group.clone(),
                    ..Default::default()
                });
            }
        }
        plan.future_work.push(direction);
    }
    if held {
        let reason = if blocked {
            "the goal is marked cannot_complete"
        } else {
            "the automatic follow-through limit was reached"
        };
        return Ok(Some(format!(
            "In-scope directions remain unqueued because {reason}. Report the remaining gap honestly."
        )));
    }
    Ok((!promoted.is_empty()).then(|| format!(
        "Continue now with the new pending todos. {WORK_BALANCE} Complete and verify each against the original request:\n{}",
        promoted.join("\n")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::todo::IntentRelevance;

    fn direction(index: u8) -> FutureDirection {
        FutureDirection {
            name: format!("Check {index}"),
            relevance: IntentRelevance::Related,
            promoted_in: Some(99), // model input cannot control the budget
        }
    }

    #[test]
    fn related_batch_is_queued_in_full_before_any_follow_up() {
        let mut plan = TodoPlan::default();
        let mut todos = vec![TodoItem {
            id: "initial".into(),
            content: "Bootstrap".into(),
            status: "completed".into(),
            stage: Some(3),
            ..Default::default()
        }];
        let previous = todos.clone();
        let mut batch: Vec<_> = (0..8).map(direction).collect();
        batch.push(FutureDirection {
            relevance: IntentRelevance::Optional,
            ..direction(8)
        });
        review(&previous, &mut todos, &mut plan, &[], Some(batch.clone())).unwrap();
        assert_eq!(todos.len(), 9);
        for (task, entry) in todos[1..].iter().zip(&plan.future_work) {
            assert_eq!(task.content, entry.name);
            assert_eq!(task.stage, Some(4));
            assert_eq!(task.status, "pending");
            assert_eq!(entry.promoted_in, Some(1));
        }
        assert_eq!(plan.future_work.len(), 9);
        assert_eq!(plan.future_work[8].promoted_in, None);
        let previous = todos.clone();
        for task in &mut todos {
            task.status = "completed".into();
        }
        assert!(
            review(&previous, &mut todos, &mut plan, &[], Some(batch))
                .unwrap()
                .is_none()
        );
        assert_eq!(todos.len(), 9);
        assert_eq!(plan.future_work.len(), 9);
    }

    #[test]
    fn expansion_rounds_survive_reload_and_end_even_for_new_names() {
        let mut plan = TodoPlan::default();
        let mut todos = vec![TodoItem {
            content: "Bootstrap".into(),
            status: "pending".into(),
            ..Default::default()
        }];
        for i in 1..=MAX_EXPANSIONS + 1 {
            let previous = todos.clone();
            todos.last_mut().unwrap().status = "completed".into();
            let note = review(
                &previous,
                &mut todos,
                &mut plan,
                &[],
                Some(vec![direction(i)]),
            )
            .unwrap()
            .unwrap();
            plan = serde_json::from_value(json!(plan)).unwrap();
            if i <= MAX_EXPANSIONS {
                assert!(note.contains("Continue now"));
                assert_eq!(plan.future_work.last().unwrap().promoted_in, Some(i));
                assert!(is_incomplete_todo(todos.last().unwrap()));
            } else {
                assert!(note.contains("limit"));
                assert_eq!(plan.future_work.last().unwrap().promoted_in, None);
                assert!(!todos.iter().any(is_incomplete_todo));
            }
        }
    }

    #[test]
    fn blocked_directions_remain_visible_without_new_work() {
        let mut plan = TodoPlan::default();
        let mut todos = vec![TodoItem {
            status: "completed".into(),
            ..Default::default()
        }];
        let goals = [TodoGoal {
            cannot_complete: Some("Target hardware unavailable".into()),
            ..Default::default()
        }];
        let note = review(&[], &mut todos, &mut plan, &goals, Some(vec![direction(1)]))
            .unwrap()
            .unwrap();
        assert!(note.contains("cannot_complete"));
        assert_eq!(todos.len(), 1);
        assert_eq!(plan.future_work[0].promoted_in, None);
    }
}
