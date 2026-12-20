//! Link the coordinator's session todos to the swarm plan.
//!
//! The todo list is the single source of truth for what the coordinator is
//! doing. Two directions:
//!
//! * Todos -> plan: [`plan_items_from_todos`] turns each lane of open todos
//!   into one plan item (`lane:<stage>:<group>`), so one agent owns a lane.
//!   Stages become default dependencies. Optional lane prerequisites name
//!   individual todo IDs, without requiring model-written plan `blocked_by` ids.
//! * Assignment: [`link_assignment`] tags the lane's todos with the worker and
//!   seeds the worker's own todo list with the lane. From then on every save
//!   on either side mirrors into the other (see `todo::link_worker_lane`).
//! * Plan -> todos: [`sync_plan`] completes a lane's todos when its plan item
//!   completes.
//!
//! Hand-written plan items (not `lane:` ids) still match todos by id, then by
//! trimmed case-insensitive content.

use crate::plan::PlanItem;
use crate::todo::TodoItem;

/// Bounded handoff snapshot from the worker's canonical, lane-synced todos.
/// Include incomplete tasks even when the worker's runtime status is ready.
pub(super) fn completion_lane_plan(todos: &[TodoItem]) -> Option<String> {
    if todos.is_empty() {
        return None;
    }
    let refs: Vec<_> = todos.iter().collect();
    let mut lines = Vec::new();
    for stage in crate::todo::stages::stage_layout(&refs) {
        for lane in stage.lanes {
            if lines.len() >= 48 {
                lines.push("… additional lanes omitted (see plan_status)".to_string());
                return Some(lines.join("\n"));
            }
            let completed = lane
                .items
                .iter()
                .filter(|&&i| todos[i].status == "completed")
                .count();
            let phase = stage
                .number
                .map(|n| format!("Phase {n} · "))
                .unwrap_or_default();
            lines.push(format!(
                "{phase}{}: {completed}/{} completed",
                jcode_swarm_core::truncate_detail(lane.group.as_deref().unwrap_or("Tasks"), 80),
                lane.items.len()
            ));
            for &index in lane.items.iter().take(12) {
                let todo = &todos[index];
                lines.push(format!(
                    "- [{}] {}",
                    todo.status,
                    jcode_swarm_core::truncate_detail(
                        &todo.content.replace(['\n', '\r'], " "),
                        180
                    )
                ));
            }
            if lane.items.len() > 12 {
                lines.push(format!(
                    "- … {} more tasks (see plan_status)",
                    lane.items.len() - 12
                ));
            }
        }
    }
    Some(lines.join("\n"))
}

fn is_open(todo: &TodoItem) -> bool {
    !matches!(todo.status.as_str(), "completed" | "cancelled")
}

use crate::todo::stages::{LANE_ID_PREFIX, lane_id};

fn is_lane_task(task_id: &str) -> bool {
    task_id.starts_with(LANE_ID_PREFIX)
}

/// Convert open todos into swarm plan items: one item per lane.
///
/// Layout comes from [`crate::todo::stages::stage_layout`]: stages run in
/// order, and inside a stage each group is a lane. A whole lane is one plan
/// item, so one agent owns it end to end and keeps its context; that agent's
/// own todo list is the lane. Every lane waits for every lane of the previous
/// stage unless it declares `lane_after` item prerequisites. Explicit
/// prerequisites replace the phase barrier, and their lane edges disappear
/// as soon as the specific items complete, not when their whole lanes finish.
/// Completed and cancelled todos are skipped; a lane with nothing open is
/// skipped and never blocks.
pub(crate) fn plan_items_from_todos(todos: &[TodoItem]) -> Vec<PlanItem> {
    // Index the full plan once. Even when the first member completed, it
    // still supplies its lane's prerequisites. Keep first-match semantics.
    let mut first_in_lane = std::collections::HashMap::new();
    let mut by_id = std::collections::HashMap::new();
    let mut open = Vec::new();
    for todo in todos {
        first_in_lane.entry(lane_id(todo)).or_insert(todo);
        by_id.entry(todo.id.as_str()).or_insert(todo);
        if is_open(todo) {
            open.push(todo);
        }
    }
    let mut items = Vec::new();
    let mut previous_stage: Vec<String> = Vec::new();
    for stage in crate::todo::stages::stage_layout(&open) {
        let mut this_stage = Vec::new();
        for lane in &stage.lanes {
            let lane_todos: Vec<&TodoItem> = lane.items.iter().map(|&i| open[i]).collect();
            let first = lane_todos[0];
            let id = lane_id(first);
            let prerequisites = first_in_lane[&id].lane_after.as_ref();
            let blocked_by = match prerequisites {
                None => previous_stage.clone(),
                Some(dependencies) => {
                    let mut blockers = Vec::new();
                    for dependency in dependencies {
                        let source = by_id.get(dependency.as_str()).copied();
                        if source.is_some_and(|todo| todo.status == "completed") {
                            continue;
                        }
                        // Missing/deleted prerequisites fail closed. A cancelled
                        // prerequisite is not successful completion either.
                        let blocker = source
                            .filter(|todo| is_open(todo))
                            .map(lane_id)
                            .unwrap_or_else(|| format!("todo:{dependency}"));
                        if !blockers.contains(&blocker) {
                            blockers.push(blocker);
                        }
                    }
                    blockers
                }
            };
            let content = match &lane.group {
                Some(group) => format!(
                    "{group}: {}",
                    lane_todos
                        .iter()
                        .map(|todo| todo.content.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                None => first.content.clone(),
            };
            items.push(PlanItem {
                content,
                status: "queued".to_string(),
                priority: first.priority.clone(),
                id: id.clone(),
                subsystem: lane.group.clone(),
                file_scope: Vec::new(),
                blocked_by,
                assigned_to: None,
            });
            this_stage.push(id);
        }
        previous_stage = this_stage;
    }
    items
}

/// The coordinator's open todos that make up plan lane `task_id`, in order.
fn lane_todos_mut<'a>(todos: &'a mut [TodoItem], task_id: &str) -> Vec<&'a mut TodoItem> {
    todos
        .iter_mut()
        .filter(|todo| is_open(todo) && lane_id(todo) == task_id)
        .collect()
}

fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn find_todo<'a>(
    todos: &'a mut [TodoItem],
    task_id: &str,
    content: &str,
) -> Option<&'a mut TodoItem> {
    // Content must always match: ids alone are not trustworthy because hand
    // written plans and todo lists both tend to use "1", "2", ... and an id
    // collision would silently complete an unrelated todo. The id only breaks
    // ties between todos with identical text.
    let wanted = normalize(content);
    if wanted.is_empty() {
        return None;
    }
    let index = todos
        .iter()
        .position(|todo| todo.id == task_id && normalize(&todo.content) == wanted)
        .or_else(|| {
            todos
                .iter()
                .position(|todo| normalize(&todo.content) == wanted)
        })?;
    todos.get_mut(index)
}

/// Pure update used by [`link_assignment`]. Returns true when `todos` changed.
pub(crate) fn apply_assignment(
    todos: &mut [TodoItem],
    task_id: &str,
    content: &str,
    worker_session: &str,
) -> bool {
    if is_lane_task(task_id) {
        // The worker owns the whole lane; its own todo list drives each
        // item's status, so only the owner is recorded here.
        let mut changed = false;
        for todo in lane_todos_mut(todos, task_id) {
            if todo.assigned_to.as_deref() != Some(worker_session) {
                todo.assigned_to = Some(worker_session.to_string());
                changed = true;
            }
        }
        return changed;
    }
    let Some(todo) = find_todo(todos, task_id, content) else {
        return false;
    };
    if !is_open(todo) {
        return false;
    }
    let mut changed = false;
    if todo.assigned_to.as_deref() != Some(worker_session) {
        todo.assigned_to = Some(worker_session.to_string());
        changed = true;
    }
    if todo.status == "pending" {
        todo.status = "in_progress".to_string();
        changed = true;
    }
    changed
}

/// Pure update used by [`sync_task_status`]. Only a successful plan
/// completion completes the todo; failures keep it open (the failed worker
/// stays visible on the row via its ✗ mark) so the coordinator decides.
pub(crate) fn apply_task_status(
    todos: &mut [TodoItem],
    task_id: &str,
    content: &str,
    plan_status: &str,
) -> bool {
    if is_lane_task(task_id) {
        if !crate::plan::is_completed_status(plan_status) {
            return false;
        }
        let mut changed = false;
        for todo in lane_todos_mut(todos, task_id) {
            todo.status = "completed".to_string();
            changed = true;
        }
        return changed;
    }
    let Some(todo) = find_todo(todos, task_id, content) else {
        return false;
    };
    if crate::plan::is_completed_status(plan_status) && todo.status != "completed" {
        todo.status = "completed".to_string();
        return true;
    }
    false
}

/// Extra context for a worker's assignment message.
///
/// For a lane, the worker's own todo list has just been set to the lane, so
/// the brief lists those todos with their details and the editing rules. For
/// a hand-written plan item, it is that todo's `details`.
pub(crate) fn assignment_brief(
    coordinator_session: &str,
    task_id: &str,
    content: &str,
) -> Option<String> {
    let mut todos = match crate::todo::load_todos(coordinator_session) {
        Ok(todos) => todos,
        Err(error) => {
            crate::logging::warn(&format!(
                "Failed to load assignment todos for {coordinator_session}: {error}"
            ));
            return None;
        }
    };
    if !is_lane_task(task_id) {
        return details_for(&mut todos, task_id, content);
    }
    let lane = crate::todo::stages::lane_todos_for_worker(&todos, task_id);
    if !lane.iter().any(is_open) {
        return None;
    }
    Some(lane_brief(&lane))
}

fn lane_brief(lane: &[TodoItem]) -> String {
    let mut brief = String::from(
        "Your todo list is this lane, in order. It stays in sync with the coordinator: \
         update it with the todo tool as you work (mark items in progress and done, add \
         details, split or add steps). Keep to this lane; message the coordinator for \
         anything outside it.\n",
    );
    for todo in lane {
        brief.push_str(&format!("- [{}] {}", todo.status, todo.content));
        if let Some(details) = todo
            .details
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            brief.push_str(&format!(": {details}"));
        }
        brief.push('\n');
    }
    brief.trim_end().to_string()
}

/// Persist a worker's linked lane before it can begin inference. Unlike the
/// best-effort assignment hook, spawn must surface persistence failures.
pub(crate) fn seed_spawn_lane(
    coordinator_session: &str,
    worker_session: &str,
    task_id: &str,
) -> anyhow::Result<String> {
    anyhow::ensure!(is_lane_task(task_id), "Invalid todo lane id: {task_id}");
    let write = crate::todo::TodoWrite::lock(coordinator_session)?;
    let mut todos = write.load()?;
    anyhow::ensure!(
        todos.iter().any(|t| is_open(t) && lane_id(t) == task_id),
        "Todo lane {task_id} has no open tasks"
    );
    // Publish the assignment only after the worker has a usable plan. On
    // failure the original worker (if any) must remain the lane's owner.
    let seeded = write.link_worker(worker_session, task_id)?;
    anyhow::ensure!(!seeded.is_empty(), "Todo lane {task_id} has no open tasks");
    apply_assignment(&mut todos, task_id, "", worker_session);
    write.save_lane(&todos, task_id)?;
    Ok(lane_brief(&seeded))
}

pub(crate) fn spawn_lane_message(initial_message: Option<&str>, brief: &str) -> String {
    match initial_message.filter(|message| !message.trim().is_empty()) {
        Some(message) => format!("{message}\n\nAuthoritative assigned todo lane:\n{brief}"),
        None => format!("Begin your assigned todo lane.\n\n{brief}"),
    }
}

fn details_for(todos: &mut [TodoItem], task_id: &str, content: &str) -> Option<String> {
    find_todo(todos, task_id, content)?
        .details
        .as_deref()
        .map(str::trim)
        .filter(|details| !details.is_empty())
        .map(str::to_string)
}

fn update_todos(
    session_id: &str,
    link: Option<(&str, &str)>,
    update: impl FnOnce(&mut Vec<TodoItem>) -> bool,
) {
    let result = (|| -> anyhow::Result<()> {
        let write = crate::todo::TodoWrite::lock(session_id)?;
        let mut todos = write.load()?;
        if let Some((worker, lane)) = link {
            write.link_worker(worker, lane)?;
        }
        if !todos.is_empty() && update(&mut todos) {
            write.save(&todos)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        crate::logging::warn(&format!(
            "swarm todo link: failed to update todos for {session_id}: {error}"
        ));
    }
}

/// Record that `worker_session` took plan task `task_id` on the coordinator's
/// matching todo. Silently does nothing when no todo matches.
pub(crate) fn link_assignment(
    coordinator_session: &str,
    task_id: &str,
    content: &str,
    worker_session: &str,
) {
    let link = is_lane_task(task_id).then_some((worker_session, task_id));
    update_todos(coordinator_session, link, |todos| {
        apply_assignment(todos, task_id, content, worker_session)
    });
}

/// Pure whole-plan reconcile: complete todos whose plan item is done and
/// record any worker assignment that has not landed yet. Idempotent.
pub(crate) fn apply_plan(todos: &mut [TodoItem], items: &[PlanItem]) -> bool {
    let mut changed = false;
    for item in items {
        if let Some(worker) = item.assigned_to.as_deref() {
            let already = if is_lane_task(&item.id) {
                lane_todos_mut(todos, &item.id)
                    .iter()
                    .all(|todo| todo.assigned_to.as_deref() == Some(worker))
            } else {
                find_todo(todos, &item.id, &item.content)
                    .is_some_and(|todo| todo.assigned_to.as_deref() == Some(worker))
            };
            if !already {
                changed |= apply_assignment(todos, &item.id, &item.content, worker);
            }
        }
        changed |= apply_task_status(todos, &item.id, &item.content, &item.status);
    }
    changed
}

/// Reconcile the coordinator's todos with the current plan. Called after
/// every plan broadcast so every completion path (turn end, `report`,
/// manual status changes) reaches the todo list without per-path hooks.
pub(crate) fn sync_plan(coordinator_session: &str, items: &[PlanItem]) {
    if items.is_empty() {
        return;
    }
    update_todos(coordinator_session, None, |todos| apply_plan(todos, items));
}

/// Re-derive a lane plan from the coordinator's todos, keeping the status and
/// owner of lanes already in `existing`. `None` when `existing` is not a lane
/// plan (hand-written plans stay authoritative) or nothing changed.
pub(crate) fn resync_lane_plan(todos: &[TodoItem], existing: &[PlanItem]) -> Option<Vec<PlanItem>> {
    if existing.is_empty() || !existing.iter().all(|item| is_lane_task(&item.id)) {
        return None;
    }
    let mut items = plan_items_from_todos(todos);
    for item in &mut items {
        if let Some(previous) = existing.iter().find(|previous| previous.id == item.id) {
            item.status = previous.status.clone();
            item.assigned_to = previous.assigned_to.clone();
        }
    }
    // Keep finished lanes that dropped out of the open todos, so a completed
    // lane is not forgotten and its dependants stay satisfied.
    for previous in existing {
        if !items.iter().any(|item| item.id == previous.id)
            && crate::plan::is_completed_status(&previous.status)
        {
            items.push(previous.clone());
        }
    }
    (items.as_slice() != existing).then_some(items)
}

/// Keep a running lane plan mirroring the coordinator's todo list on every
/// todo save, so lanes added or reshaped mid-run are picked up without a
/// relaunch. Returns the swarm id when the plan changed.
pub(crate) async fn resync_plan_after_todo_save(
    session_id: &str,
    todos: &[TodoItem],
    swarm_members: &std::sync::Arc<
        tokio::sync::RwLock<std::collections::HashMap<String, super::SwarmMember>>,
    >,
    swarm_plans: &std::sync::Arc<
        tokio::sync::RwLock<std::collections::HashMap<String, super::VersionedPlan>>,
    >,
    swarm_coordinators: &std::sync::Arc<
        tokio::sync::RwLock<std::collections::HashMap<String, String>>,
    >,
) -> Option<String> {
    let swarm_id = swarm_members
        .read()
        .await
        .get(session_id)
        .and_then(|member| member.swarm_id.clone())?;
    if swarm_coordinators
        .read()
        .await
        .get(&swarm_id)
        .map(String::as_str)
        != Some(session_id)
    {
        return None;
    }
    let mut plans = swarm_plans.write().await;
    // Worker-owned lanes are dispatched without a launch call, so the first
    // save that has one seeds the lane plan that status views read.
    let wants_plan = todos.iter().any(crate::todo::stages::lane_requests_worker);
    if wants_plan
        && plans
            .get(&swarm_id)
            .is_none_or(|plan| plan.items.is_empty())
    {
        let items = plan_items_from_todos(todos);
        if !items.is_empty() {
            let plan = plans
                .entry(swarm_id.clone())
                .or_insert_with(super::VersionedPlan::new);
            plan.replace_items(items);
            plan.participants.insert(session_id.to_string());
            plan.version += 1;
            return Some(swarm_id);
        }
    }
    let plan = plans.get_mut(&swarm_id)?;
    let items = resync_lane_plan(todos, &plan.items)?;
    plan.replace_items(items);
    plan.version += 1;
    Some(swarm_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn todo(id: &str, status: &str, stage: Option<u32>) -> TodoItem {
        TodoItem {
            id: id.to_string(),
            content: format!("task {id}"),
            status: status.to_string(),
            priority: "high".to_string(),
            stage,
            ..Default::default()
        }
    }

    fn laned(id: &str, stage: u32, group: &str) -> TodoItem {
        let mut item = todo(id, "pending", Some(stage));
        item.group = Some(group.to_string());
        item
    }

    #[test]
    fn completion_lane_snapshot_preserves_incomplete_and_cancelled_tasks() {
        let mut completed = laned("offline", 1, "security");
        completed.status = "completed".into();
        let mut cancelled = laned("obsolete", 1, "security");
        cancelled.status = "cancelled".into();
        let snapshot = completion_lane_plan(&[
            completed,
            laned("live acceptance", 1, "security"),
            cancelled,
        ])
        .unwrap();
        assert!(snapshot.contains("Phase 1 · security: 1/3 completed"));
        assert!(snapshot.contains("- [completed] task offline"));
        assert!(snapshot.contains("- [pending] task live acceptance"));
        assert!(snapshot.contains("- [cancelled] task obsolete"));
        assert_eq!(completion_lane_plan(&[]), None);
    }

    #[test]
    fn completion_lane_snapshot_bounds_tasks_and_preserves_total() {
        let todos: Vec<_> = (0..30).map(|i| laned(&i.to_string(), 2, "tests")).collect();
        let snapshot = completion_lane_plan(&todos).unwrap();
        assert!(snapshot.contains("0/30 completed"));
        assert!(snapshot.contains("18 more tasks"));
        assert_eq!(snapshot.lines().count(), 14);
    }

    fn deps(items: &[PlanItem]) -> Vec<(String, Vec<String>)> {
        items
            .iter()
            .map(|item| (item.id.clone(), item.blocked_by.clone()))
            .collect()
    }

    #[test]
    fn explicit_item_completion_releases_lane_before_source_lane_or_phase() {
        let mut early = laned("consumer", 2, "consumer");
        early.lane_after = Some(vec!["contract".into()]);
        let mut todos = vec![
            laned("contract", 1, "api"),
            laned("implementation", 1, "api"),
            laned("unrelated", 1, "docs"),
            early,
            laned("default", 2, "default"),
        ];
        let before = plan_items_from_todos(&todos);
        let consumer = before
            .iter()
            .find(|item| item.id == "lane:2:consumer")
            .unwrap();
        assert_eq!(consumer.blocked_by, vec!["lane:1:api"]);
        assert!(
            !crate::plan::summarize_plan_graph(&before)
                .ready_ids
                .contains(&consumer.id)
        );
        todos[0].status = "completed".into();
        let after = resync_lane_plan(&todos, &before).unwrap();
        assert_eq!(
            crate::plan::newly_ready_item_ids(&before, &after),
            vec!["lane:2:consumer"]
        );
        let default = after
            .iter()
            .find(|item| item.id == "lane:2:default")
            .unwrap();
        assert_eq!(default.blocked_by, vec!["lane:1:api", "lane:1:docs"]);
        assert_eq!(todos[1].status, "pending");
    }

    #[test]
    fn explicit_dependencies_require_all_items_and_fail_closed_on_removal_or_cancel() {
        let mut consumer = laned("consumer", 3, "consumer");
        consumer.lane_after = Some(vec!["a".into(), "b".into()]);
        let mut todos = vec![laned("a", 1, "source"), laned("b", 1, "source"), consumer];
        assert_eq!(
            plan_items_from_todos(&todos)[1].blocked_by,
            vec!["lane:1:source"]
        );
        todos[0].status = "completed".into();
        assert_eq!(
            plan_items_from_todos(&todos)[1].blocked_by,
            vec!["lane:1:source"]
        );
        todos[1].status = "cancelled".into();
        let cancelled = plan_items_from_todos(&todos);
        assert!(
            crate::plan::summarize_plan_graph(&cancelled)
                .ready_ids
                .is_empty()
        );
        todos.remove(1);
        assert!(
            crate::plan::summarize_plan_graph(&plan_items_from_todos(&todos))
                .ready_ids
                .is_empty()
        );
    }

    #[test]
    fn worker_item_save_unblocks_consumer_while_worker_lane_is_unfinished() {
        let _guard = crate::storage::lock_test_env();
        let home = tempfile::TempDir::new().unwrap();
        let previous_home = jcode_env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", home.path());
        let mut consumer = laned("consumer", 2, "consumer");
        consumer.lane_after = Some(vec!["contract".into()]);
        let todos = vec![
            laned("contract", 1, "api"),
            laned("implementation", 1, "api"),
            laned("unrelated", 1, "docs"),
            consumer,
        ];
        crate::todo::save_todos("early-coordinator", &todos).unwrap();
        let before = plan_items_from_todos(&todos);
        seed_spawn_lane("early-coordinator", "early-worker", "lane:1:api").unwrap();
        let mut worker = crate::todo::load_todos("early-worker").unwrap();
        worker[0].status = "completed".into();
        crate::todo::save_todos("early-worker", &worker).unwrap();
        let updated = crate::todo::load_todos("early-coordinator").unwrap();
        let after = resync_lane_plan(&updated, &before).unwrap();
        assert!(
            crate::plan::summarize_plan_graph(&after)
                .ready_ids
                .contains(&"lane:2:consumer".into())
        );
        assert_eq!(updated[1].status, "pending");
        assert_eq!(updated[2].status, "pending");
        if let Some(previous_home) = previous_home {
            crate::env::set_var("JCODE_HOME", previous_home);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
    }

    #[test]
    fn sequential_todos_chain() {
        let items =
            plan_items_from_todos(&[todo("a", "pending", None), todo("b", "pending", None)]);
        assert_eq!(
            deps(&items),
            vec![
                ("lane:todo:a".into(), vec![]),
                ("lane:todo:b".into(), vec!["lane:todo:a".to_string()])
            ]
        );
    }

    #[test]
    fn each_lane_is_one_item_and_stages_chain() {
        let items = plan_items_from_todos(&[
            laned("p1", 1, "parser"),
            laned("u1", 1, "ui"),
            laned("p2", 1, "parser"),
            laned("i1", 2, "integration"),
            laned("i2", 2, "integration"),
            laned("r1", 2, "release"),
        ]);
        let stage_one = vec!["lane:1:parser".to_string(), "lane:1:ui".to_string()];
        assert_eq!(
            deps(&items),
            vec![
                ("lane:1:parser".into(), vec![]),
                ("lane:1:ui".into(), vec![]),
                ("lane:2:integration".into(), stage_one.clone()),
                ("lane:2:release".into(), stage_one),
            ]
        );
        // One agent gets the whole lane, so the item names every step.
        assert_eq!(items[0].content, "parser: task p1, task p2");
        assert_eq!(items[0].subsystem.as_deref(), Some("parser"));
    }

    #[test]
    fn stages_order_and_completed_todos_are_skipped() {
        let items = plan_items_from_todos(&[
            todo("done", "completed", Some(1)),
            todo("a", "pending", Some(1)),
            todo("b", "pending", Some(2)),
            todo("c", "in_progress", Some(2)),
            todo("d", "pending", Some(3)),
            todo("x", "cancelled", Some(3)),
        ]);
        let lane = |id: &str| format!("lane:todo:{id}");
        assert_eq!(
            deps(&items),
            vec![
                (lane("a"), vec![]),
                (lane("b"), vec![lane("a")]),
                (lane("c"), vec![lane("a")]),
                (lane("d"), vec![lane("b"), lane("c")]),
            ]
        );
        assert!(items.iter().all(|item| item.status == "queued"));
    }

    #[test]
    fn details_reach_the_matching_todo_only() {
        let mut todos = vec![todo("a", "pending", None), todo("b", "pending", None)];
        todos[0].details = Some("  Edit src/x.rs; keep API stable.  ".into());
        assert_eq!(
            details_for(&mut todos, "a", "task a").as_deref(),
            Some("Edit src/x.rs; keep API stable.")
        );
        assert_eq!(details_for(&mut todos, "b", "task b"), None);
        todos[1].details = Some("   ".into());
        assert_eq!(details_for(&mut todos, "b", "task b"), None);
    }

    #[test]
    fn plain_plan_items_keep_details_brief() {
        let mut todos = vec![todo("plain", "pending", None)];
        todos[0].details = Some("Edit src/a.rs only.".into());
        assert!(!is_lane_task("plain"));
        assert_eq!(
            details_for(&mut todos, "plain", "task plain").as_deref(),
            Some("Edit src/a.rs only.")
        );
    }

    #[test]
    fn assignment_matches_by_id_then_content() {
        let mut todos = vec![todo("a", "pending", None), todo("b", "pending", None)];
        assert!(apply_assignment(&mut todos, "a", "task a", "session_fox_1"));
        assert_eq!(todos[0].assigned_to.as_deref(), Some("session_fox_1"));
        assert_eq!(todos[0].status, "in_progress");

        assert!(apply_assignment(
            &mut todos,
            "plan-7",
            "  Task   B ",
            "session_ox_2"
        ));
        assert_eq!(todos[1].assigned_to.as_deref(), Some("session_ox_2"));
        assert!(!apply_assignment(
            &mut todos,
            "zzz",
            "nothing",
            "session_ox_2"
        ));
    }

    #[test]
    fn only_success_completes_the_todo() {
        let mut todos = vec![todo("a", "in_progress", None)];
        assert!(!apply_task_status(&mut todos, "a", "task a", "failed"));
        assert_eq!(todos[0].status, "in_progress");
        assert!(apply_task_status(&mut todos, "a", "task a", "done"));
        assert_eq!(todos[0].status, "completed");
    }

    #[test]
    fn plan_reconcile_links_lanes_and_completes_idempotently() {
        let mut todos = vec![
            laned("p1", 1, "parser"),
            laned("p2", 1, "parser"),
            laned("u1", 1, "ui"),
        ];
        let mut items = plan_items_from_todos(&todos);
        items[0].assigned_to = Some("session_fox_1".into());
        items[0].status = "done".into();
        items[1].assigned_to = Some("session_ox_2".into());
        items[1].status = "running".into();
        assert!(apply_plan(&mut todos, &items));
        // A finished lane completes every todo in it, owned by one worker.
        assert_eq!(todos[0].status, "completed");
        assert_eq!(todos[1].status, "completed");
        assert_eq!(todos[0].assigned_to.as_deref(), Some("session_fox_1"));
        assert_eq!(todos[1].assigned_to.as_deref(), Some("session_fox_1"));
        // A running lane's status is driven by the worker's own todo list,
        // so assignment only records the owner.
        assert_eq!(todos[2].status, "pending");
        assert_eq!(todos[2].assigned_to.as_deref(), Some("session_ox_2"));
        assert!(!apply_plan(&mut todos, &items), "second pass is a no-op");
    }

    #[test]
    fn flat_plan_hands_self_or_previous_worker_assignment_to_exact_worker() {
        for owner in ["@self", "session_previous_worker"] {
            let mut todos = vec![todo("a", "in_progress", None)];
            todos[0].assigned_to = Some(owner.into());
            let item = PlanItem {
                id: "a".into(),
                content: "task a".into(),
                status: "running".into(),
                priority: "high".into(),
                subsystem: None,
                file_scope: vec![],
                blocked_by: vec![],
                assigned_to: Some("session_next_worker".into()),
            };

            assert!(
                apply_plan(&mut todos, std::slice::from_ref(&item)),
                "{owner}"
            );
            assert_eq!(todos[0].assigned_to.as_deref(), Some("session_next_worker"));
            assert_eq!(todos[0].status, "in_progress");
            assert!(
                !apply_plan(&mut todos, &[item]),
                "an exact worker match must be a no-op"
            );
        }
    }

    #[test]
    fn lane_plan_hands_self_assignment_to_worker_without_changing_statuses() {
        let mut todos = vec![laned("p1", 1, "parser"), laned("p2", 1, "parser")];
        todos[0].status = "in_progress".into();
        todos[0].assigned_to = Some("@self".into());
        todos[1].assigned_to = Some("session_worker".into());
        let mut items = plan_items_from_todos(&todos);
        items[0].assigned_to = Some("session_worker".into());
        items[0].status = "running".into();

        assert!(apply_plan(&mut todos, &items));
        assert!(
            todos
                .iter()
                .all(|todo| todo.assigned_to.as_deref() == Some("session_worker"))
        );
        assert_eq!(todos[0].status, "in_progress");
        assert_eq!(todos[1].status, "pending");
        assert!(!apply_plan(&mut todos, &items));
    }

    #[test]
    fn lane_plan_resyncs_from_todos_keeping_running_state() {
        let mut todos = vec![laned("p1", 1, "parser"), laned("u1", 1, "ui")];
        let mut plan = plan_items_from_todos(&todos);
        plan[0].status = "running".into();
        plan[0].assigned_to = Some("session_fox_1".into());
        // A lane added mid-run shows up; the running lane keeps its state.
        todos.push(laned("d1", 1, "docs"));
        let next = resync_lane_plan(&todos, &plan).expect("plan changed");
        let ids: Vec<&str> = next.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["lane:1:parser", "lane:1:ui", "lane:1:docs"]);
        assert_eq!(next[0].status, "running");
        assert_eq!(next[0].assigned_to.as_deref(), Some("session_fox_1"));
        // Same todos again: nothing to do.
        assert_eq!(resync_lane_plan(&todos, &next), None);
        // A finished lane leaving the open todos is kept as done.
        let mut done = next.clone();
        done[1].status = "done".into();
        todos.retain(|t| t.id != "u1");
        let after = resync_lane_plan(&todos, &done).expect("plan changed");
        assert!(
            after
                .iter()
                .any(|i| i.id == "lane:1:ui" && i.status == "done")
        );
        // Hand-written plans are left alone.
        let mut hand = plan.clone();
        hand[0].id = "custom".into();
        assert_eq!(resync_lane_plan(&todos, &hand), None);
    }

    #[test]
    fn spawn_lane_message_starts_without_a_duplicate_prompt() {
        let brief = lane_brief(&[laned("p1", 1, "parser")]);
        let startup = spawn_lane_message(None, &brief);
        assert!(startup.starts_with("Begin your assigned todo lane."));
        assert!(startup.contains("task p1"));
        assert_eq!(startup, spawn_lane_message(Some("  "), &brief));
        let startup = spawn_lane_message(Some("Extra context"), &brief);
        assert!(startup.starts_with("Extra context\n\nAuthoritative assigned todo lane:"));
        assert!(startup.ends_with(&brief));
    }

    #[test]
    fn spawn_lane_seeding_persists_only_the_explicit_phase_lane() {
        let _guard = crate::storage::lock_test_env();
        let home = tempfile::TempDir::new().unwrap();
        let previous_home = jcode_env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", home.path());
        crate::todo::save_todos(
            "spawn-coordinator",
            &[
                laned("p1", 1, "parser"),
                laned("p2", 1, "parser"),
                laned("later", 2, "parser"),
            ],
        )
        .unwrap();
        let brief = seed_spawn_lane("spawn-coordinator", "spawn-worker", "lane:1:parser").unwrap();
        let seeded = crate::todo::load_todos("spawn-worker").unwrap();
        assert_eq!(seeded.len(), 2);
        assert!(brief.contains("task p1"));
        assert!(!brief.contains("task later"));
        let coordinator = crate::todo::load_todos("spawn-coordinator").unwrap();
        assert_eq!(coordinator[0].assigned_to.as_deref(), Some("spawn-worker"));
        assert_eq!(coordinator[2].assigned_to, None);
        assert!(seed_spawn_lane("spawn-coordinator", "empty-worker", "lane:3:parser").is_err());
        assert!(seed_spawn_lane("spawn-coordinator", "empty-worker", "parser").is_err());
        let mut updated = seeded;
        updated[0].status = "completed".into();
        crate::todo::save_todos("spawn-worker", &updated).unwrap();
        assert_eq!(
            crate::todo::load_todos("spawn-coordinator").unwrap()[0].status,
            "completed"
        );
        assert!(assignment_brief("spawn-coordinator", "lane:1:parser", "").is_some());
        updated[1].status = "completed".into();
        crate::todo::save_todos("spawn-worker", &updated).unwrap();
        assert!(assignment_brief("spawn-coordinator", "lane:1:parser", "").is_none());
        assert!(seed_spawn_lane("spawn-coordinator", "retry", "lane:1:parser").is_err());
        assert!(!crate::todo::todos_exist("retry").unwrap());
        // A directory at the destination forces the atomic todo save to fail.
        std::fs::create_dir(home.path().join("todos/blocked-worker.json")).unwrap();
        let before = crate::todo::load_todos("spawn-coordinator").unwrap();
        assert!(seed_spawn_lane("spawn-coordinator", "blocked-worker", "lane:2:parser").is_err());
        assert_eq!(
            crate::todo::load_todos("spawn-coordinator").unwrap(),
            before
        );
        assert!(
            !home
                .path()
                .join("todos/blocked-worker-lane-links.json")
                .exists()
        );

        seed_spawn_lane("spawn-coordinator", "first", "lane:2:parser").unwrap();
        let mut late = crate::todo::load_todos("first").unwrap();
        assert!(seed_spawn_lane("spawn-coordinator", "blocked-worker", "lane:2:parser").is_err());
        late[0].status = "in_progress".into();
        crate::todo::save_todos("first", &late).unwrap();
        let owner = &crate::todo::load_todos("spawn-coordinator").unwrap()[2];
        assert_eq!(owner.status, "in_progress");
        assert_eq!(owner.assigned_to.as_deref(), Some("first"));
        seed_spawn_lane("spawn-coordinator", "second", "lane:2:parser").unwrap();
        let replaced = crate::todo::load_todos("spawn-coordinator").unwrap();
        assert_eq!(replaced[2].assigned_to.as_deref(), Some("second"));
        late[0].status = "completed".into();
        crate::todo::save_todos("first", &late).unwrap();
        assert_eq!(
            crate::todo::load_todos("spawn-coordinator").unwrap(),
            replaced
        );
        assert_eq!(
            crate::todo::load_todos("second").unwrap()[0].status,
            "in_progress"
        );
        crate::todo::save_todos("second", &late).unwrap();
        assert_eq!(
            crate::todo::load_todos("spawn-coordinator").unwrap()[2].status,
            "completed"
        );
        if let Some(previous_home) = previous_home {
            crate::env::set_var("JCODE_HOME", previous_home);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
    }

    #[test]
    fn lane_brief_lists_steps_with_details_and_rules() {
        let mut todos = vec![laned("p1", 1, "parser"), laned("p2", 1, "parser")];
        todos[1].details = Some("touch src/lexer.rs".into());
        let lane = crate::todo::stages::lane_todos_for_worker(&todos, "lane:1:parser");
        let brief = lane_brief(&lane);
        assert!(brief.starts_with("Your todo list is this lane"), "{brief}");
        assert!(brief.contains("- [pending] task p1\n"), "{brief}");
        assert!(
            brief.ends_with("- [pending] task p2: touch src/lexer.rs"),
            "{brief}"
        );
    }

    #[test]
    fn colliding_ids_never_touch_an_unrelated_todo() {
        // A hand-proposed plan and the todo list both number from "1".
        let mut todos = vec![TodoItem {
            id: "1".into(),
            content: "write the release notes".into(),
            status: "pending".into(),
            ..Default::default()
        }];
        let item = PlanItem {
            id: "1".into(),
            content: "refactor the parser".into(),
            status: "done".into(),
            priority: "high".into(),
            subsystem: None,
            file_scope: vec![],
            blocked_by: vec![],
            assigned_to: Some("session_fox_1".into()),
        };
        assert!(!apply_plan(&mut todos, &[item]));
        assert_eq!(todos[0].status, "pending");
        assert!(todos[0].assigned_to.is_none());
    }

    #[test]
    fn duplicate_text_prefers_matching_id() {
        let mut todos = vec![todo("a", "pending", None), todo("b", "pending", None)];
        todos[1].content = "task a".into();
        assert!(apply_assignment(&mut todos, "b", "task a", "session_ox_2"));
        assert!(todos[0].assigned_to.is_none());
        assert_eq!(todos[1].assigned_to.as_deref(), Some("session_ox_2"));
    }

    #[test]
    fn edge_inputs_are_noops() {
        assert!(plan_items_from_todos(&[]).is_empty());
        assert!(plan_items_from_todos(&[todo("a", "completed", Some(1))]).is_empty());
        let mut empty: Vec<TodoItem> = vec![];
        assert!(!apply_plan(
            &mut empty,
            &plan_items_from_todos(&[todo("a", "pending", None)])
        ));
        // A completed todo is not reopened or reassigned by a later running item.
        let mut todos = vec![todo("a", "completed", None)];
        let mut items = plan_items_from_todos(&[todo("a", "pending", None)]);
        items[0].status = "running".into();
        items[0].assigned_to = Some("session_fox_1".into());
        apply_plan(&mut todos, &items);
        assert_eq!(todos[0].status, "completed");
    }
}
