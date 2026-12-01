//! Stage and lane layout for a todo list, shared by the swarm plan builder and
//! every renderer so execution order and display can never disagree.
//!
//! * Stages run down, in order of first appearance in the list. Every todo
//!   with the same `stage` number joins one stage, wherever it appears.
//! * A todo without a `stage` is a stage of its own, so an unstaged list stays
//!   a plain sequential checklist.
//! * Lanes run across. Inside a stage, todos that share a `group` form one
//!   lane that runs in list order. Different lanes run in parallel. An
//!   ungrouped todo is a lane of its own.

use crate::TodoItem;

#[cfg(test)]
#[path = "lane_dependency_tests.rs"]
mod lane_dependency_tests;

/// One parallel lane inside a stage: indices into the original todo slice,
/// in list order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoLane {
    pub group: Option<String>,
    pub items: Vec<usize>,
}

/// One stage: lanes that run in parallel, in first-appearance order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoStage {
    /// The model-written stage number, `None` for an unstaged todo.
    pub number: Option<u32>,
    pub lanes: Vec<TodoLane>,
}

impl TodoStage {
    pub fn item_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.lanes
            .iter()
            .flat_map(|lane| lane.items.iter().copied())
    }

    pub fn len(&self) -> usize {
        self.lanes.iter().map(|lane| lane.items.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Trimmed, non-empty group label.
pub fn lane_group(todo: &TodoItem) -> Option<String> {
    todo.group
        .as_deref()
        .map(str::trim)
        .filter(|group| !group.is_empty())
        .map(str::to_string)
}

/// True when any todo declares a stage, which switches renderers to the
/// stage grid.
pub fn has_stages<'a>(todos: impl IntoIterator<Item = &'a TodoItem>) -> bool {
    todos.into_iter().any(|todo| todo.stage.is_some())
}

/// Prefix of swarm plan item ids that stand for a whole lane of todos.
pub const LANE_ID_PREFIX: &str = "lane:";

/// Stable id of the lane a todo belongs to: `lane:<stage>:<group>` for a
/// grouped todo, or `lane:todo:<id>` for an ungrouped one (a lane of one).
pub fn lane_id(todo: &TodoItem) -> String {
    match lane_group(todo) {
        Some(group) => format!(
            "{LANE_ID_PREFIX}{}:{group}",
            todo.stage.map(|n| n.to_string()).unwrap_or_default()
        ),
        None => format!("{LANE_ID_PREFIX}todo:{}", todo.id),
    }
}

/// Lay out `todos` into stages and lanes. Every index appears exactly once.
pub fn stage_layout(todos: &[&TodoItem]) -> Vec<TodoStage> {
    let mut stages: Vec<TodoStage> = Vec::new();
    for (index, todo) in todos.iter().enumerate() {
        let stage_index = match todo.stage {
            Some(number) => match stages.iter().position(|s| s.number == Some(number)) {
                Some(found) => found,
                None => {
                    stages.push(TodoStage {
                        number: Some(number),
                        lanes: Vec::new(),
                    });
                    stages.len() - 1
                }
            },
            None => {
                stages.push(TodoStage {
                    number: None,
                    lanes: Vec::new(),
                });
                stages.len() - 1
            }
        };
        let stage = &mut stages[stage_index];
        let group = lane_group(todo);
        let existing = group.as_ref().and_then(|group| {
            stage
                .lanes
                .iter()
                .position(|l| l.group.as_ref() == Some(group))
        });
        match existing {
            Some(lane) => stage.lanes[lane].items.push(index),
            None => stage.lanes.push(TodoLane {
                group,
                items: vec![index],
            }),
        }
    }
    stages
}

/// Validate lane-wide prerequisites against phase order of first appearance,
/// not numeric phase labels. Restricting edges to earlier phases prevents cycles.
pub fn validate_lane_dependencies(todos: &[TodoItem]) -> Result<(), String> {
    let refs: Vec<_> = todos.iter().collect();
    let stages = stage_layout(&refs);
    let mut positions = std::collections::HashMap::new();
    for (phase, stage) in stages.iter().enumerate() {
        for index in stage.item_indices() {
            if positions.insert(todos[index].id.as_str(), phase).is_some() {
                return Err(format!("duplicate todo id {:?}", todos[index].id));
            }
        }
    }
    for (phase, stage) in stages.iter().enumerate() {
        for lane in &stage.lanes {
            if let Some(owner) = todos[lane.items[0]].lane_owner.as_deref()
                && !matches!(owner, "worker" | "self")
            {
                return Err(format!(
                    "lane owner must be \"worker\" or \"self\", got {owner:?}"
                ));
            }
            let expected = &todos[lane.items[0]].lane_after;
            if lane.items.iter().any(|&i| &todos[i].lane_after != expected) {
                return Err("lane_after must be consistent across every lane member".into());
            }
            let Some(dependencies) = expected else {
                continue;
            };
            if dependencies.is_empty() {
                return Err(
                    "lane_after must be nonempty, or null for the default phase barrier".into(),
                );
            }
            let mut seen = std::collections::HashSet::new();
            for id in dependencies {
                if id.trim().is_empty() || !seen.insert(id) {
                    return Err("lane_after must contain unique nonempty todo IDs".into());
                }
                match positions.get(id.as_str()) {
                    Some(&position) if position < phase => {}
                    Some(_) => {
                        return Err(format!(
                            "lane_after todo {id:?} must be in a strictly earlier phase"
                        ));
                    }
                    None => return Err(format!("unknown lane_after todo {id:?}")),
                }
            }
        }
    }
    Ok(())
}

/// Whether this todo's lane asked for a dedicated auto-spawned swarm worker.
pub fn lane_requests_worker(todo: &TodoItem) -> bool {
    todo.lane_owner.as_deref() == Some(crate::LANE_OWNER_WORKER)
}

/// Make `lane_owner` lane-wide: every member takes the value of the lane's
/// first member that sets one, so adding an item to a worker lane keeps it a
/// worker lane and a single-item edit flips the whole lane.
pub fn normalize_lane_owners(todos: &mut [TodoItem]) {
    let mut owners: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    for todo in todos.iter() {
        let entry = owners.entry(lane_id(todo)).or_insert(None);
        if entry.is_none() {
            *entry = todo.lane_owner.clone();
        }
    }
    for todo in todos.iter_mut() {
        let owner = owners.get(&lane_id(todo)).cloned().flatten();
        // `self` is the default; store only the meaningful value.
        todo.lane_owner = owner.filter(|owner| owner != "self");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn todo(id: &str, stage: Option<u32>, group: Option<&str>) -> TodoItem {
        TodoItem {
            id: id.to_string(),
            content: id.to_string(),
            status: "pending".to_string(),
            priority: "high".to_string(),
            stage,
            group: group.map(str::to_string),
            ..Default::default()
        }
    }

    fn shape(todos: &[TodoItem]) -> Vec<Vec<Vec<usize>>> {
        let refs: Vec<&TodoItem> = todos.iter().collect();
        stage_layout(&refs)
            .into_iter()
            .map(|stage| stage.lanes.into_iter().map(|lane| lane.items).collect())
            .collect()
    }

    #[test]
    fn unstaged_list_is_sequential() {
        let todos = [todo("a", None, None), todo("b", None, Some("g"))];
        assert_eq!(shape(&todos), vec![vec![vec![0]], vec![vec![1]]]);
    }

    #[test]
    fn groups_become_lanes_and_stage_numbers_collect_across_the_list() {
        let todos = [
            todo("p1", Some(1), Some("parser")),
            todo("u1", Some(1), Some("ui")),
            todo("p2", Some(1), Some("parser")),
            todo("loose", Some(1), None),
            todo("i1", Some(2), Some("integration")),
            todo("d1", Some(1), Some("docs")),
        ];
        assert_eq!(
            shape(&todos),
            vec![vec![vec![0, 2], vec![1], vec![3], vec![5]], vec![vec![4]],]
        );
    }
}

/// A swarm lane owned by one worker: the coordinator's todos whose
/// [`lane_id`] is `lane` are mirrored into the worker's own todo list.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LaneLink {
    pub coordinator: String,
    pub worker: String,
    pub lane: String,
}

/// Seed (or refresh) a worker's todo list from the coordinator's lane: the
/// worker gets exactly the lane's todos, minus coordinator-only bookkeeping.
pub fn lane_todos_for_worker(coordinator_todos: &[TodoItem], lane: &str) -> Vec<TodoItem> {
    coordinator_todos
        .iter()
        .filter(|todo| lane_id(todo) == lane)
        .map(|todo| TodoItem {
            assigned_to: None,
            blocked_by: Vec::new(),
            waiting_reason: None,
            waiting_on: Vec::new(),
            ..todo.clone()
        })
        .collect()
}

/// Pin worker-authored todos to their assigned coordinator lane before local
/// persistence. Only lane identity changes: task edits and session-local
/// bookkeeping stay with the worker. A missing lane leaves the list alone.
pub fn canonicalize_worker_lane(
    coordinator_todos: &[TodoItem],
    link: &LaneLink,
    worker_todos: &[TodoItem],
) -> Vec<TodoItem> {
    let Some(template) = coordinator_todos
        .iter()
        .find(|todo| lane_id(todo) == link.lane)
    else {
        return worker_todos.to_vec();
    };
    worker_todos
        .iter()
        .map(|todo| TodoItem {
            stage: template.stage,
            group: template.group.clone(),
            lane_after: template.lane_after.clone(),
            // Inside a worker's own list the lane is the worker's: it must
            // never re-dispatch it, so ownership stays coordinator-side.
            lane_owner: None,
            ..todo.clone()
        })
        .collect()
}

/// Write a worker's current todo list back over its lane in the coordinator's
/// list. Last save wins: the worker's version replaces the lane wholesale, in
/// place, so items it added, split, reworded, or removed show up for the
/// coordinator. Every returned item is forced into the lane (same stage and
/// group) and tagged with the worker, so a worker can never move work into
/// another lane. Returns `None` when nothing changed.
pub fn merge_worker_lane(
    coordinator_todos: &[TodoItem],
    link: &LaneLink,
    worker_todos: &[TodoItem],
) -> Option<Vec<TodoItem>> {
    let first = coordinator_todos
        .iter()
        .position(|todo| lane_id(todo) == link.lane)?;
    let template = coordinator_todos[first].clone();
    let other_ids: std::collections::HashSet<&str> = coordinator_todos
        .iter()
        .filter(|todo| lane_id(todo) != link.lane)
        .map(|todo| todo.id.as_str())
        .collect();
    let lane: Vec<TodoItem> = worker_todos
        .iter()
        .map(|todo| {
            let mut item = todo.clone();
            item.stage = template.stage;
            item.group = template.group.clone();
            item.lane_after = template.lane_after.clone();
            item.lane_owner = template.lane_owner.clone();
            item.assigned_to = Some(link.worker.clone());
            if other_ids.contains(item.id.as_str()) {
                item.id = format!("{}:{}", link.worker, item.id);
            }
            // Background task IDs belong to the destination session, not the
            // worker. New items get no references from the source session.
            // The reason describes those IDs, so it travels with them.
            (item.waiting_on, item.waiting_reason) = match coordinator_todos
                .iter()
                .find(|old| lane_id(old) == link.lane && old.id == item.id)
            {
                Some(old) => (old.waiting_on.clone(), old.waiting_reason.clone()),
                // A newly introduced worker item cannot inherit another session's waits.
                None => (Vec::new(), None),
            };
            item
        })
        .collect();
    // An ungrouped lane is keyed by its todo id; a worker that renamed or
    // removed it would orphan the link, so keep that single item stable.
    if template.group.is_none() && lane.iter().all(|todo| todo.id != template.id) {
        return None;
    }
    let mut merged = Vec::with_capacity(coordinator_todos.len() + lane.len());
    let mut inserted = false;
    for todo in coordinator_todos {
        if lane_id(todo) == link.lane {
            if !inserted {
                merged.extend(lane.iter().cloned());
                inserted = true;
            }
        } else {
            merged.push(todo.clone());
        }
    }
    (merged != coordinator_todos).then_some(merged)
}

/// Id prefix of todos mirrored from a backend's own todo tool (Claude Code's
/// TodoWrite). Every other item is jcode-owned, such as a seeded lane task.
pub const NATIVE_TODO_ID_PREFIX: &str = "todowrite-";

fn is_native_mirror(todo: &TodoItem) -> bool {
    todo.id.starts_with(NATIVE_TODO_ID_PREFIX)
}

/// Mirror a full-list native todo write (`{"todos":[{content,status}]}`) into
/// a jcode list. jcode-owned items stay and take the status of a same-named
/// entry; earlier mirrored items are replaced by the new list. `None` when the
/// input is not a todo list or nothing changed.
pub fn merge_native_todo_write(
    current: &[TodoItem],
    input: &serde_json::Value,
) -> Option<Vec<TodoItem>> {
    let mut merged: Vec<TodoItem> = current
        .iter()
        .filter(|todo| !is_native_mirror(todo))
        .cloned()
        .collect();
    for entry in input.get("todos")?.as_array()? {
        let Some(content) = entry
            .get("content")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|content| !content.is_empty())
        else {
            continue;
        };
        let status = match entry.get("status").and_then(serde_json::Value::as_str) {
            Some(status @ ("in_progress" | "completed")) => status,
            _ => "pending",
        };
        if let Some(todo) = merged.iter_mut().find(|todo| todo.content == content) {
            todo.status = status.to_string();
            continue;
        }
        let mut todo = current
            .iter()
            .find(|todo| is_native_mirror(todo) && todo.content == content)
            .cloned()
            .unwrap_or_else(|| TodoItem {
                id: (1..)
                    .map(|n| format!("{NATIVE_TODO_ID_PREFIX}{n}"))
                    .find(|id| !current.iter().chain(&merged).any(|todo| &todo.id == id))
                    .unwrap_or_default(),
                content: content.to_string(),
                priority: "medium".to_string(),
                ..Default::default()
            });
        todo.status = status.to_string();
        merged.push(todo);
    }
    (merged != current).then_some(merged)
}

/// Complete the open jcode-owned items, which a backend without jcode's `todo`
/// tool cannot see. Mirrored items keep the backend's own status.
pub fn complete_unmirrored(todos: &mut [TodoItem]) -> bool {
    let mut changed = false;
    for todo in todos
        .iter_mut()
        .filter(|todo| !is_native_mirror(todo) && crate::is_incomplete_todo(todo))
    {
        todo.status = "completed".to_string();
        changed = true;
    }
    changed
}

#[cfg(test)]
mod native_mirror_tests {
    use super::*;
    use serde_json::json;

    fn seeded() -> TodoItem {
        TodoItem {
            id: "lane-1".into(),
            content: "Write docs".into(),
            status: "pending".into(),
            priority: "high".into(),
            group: Some("docs".into()),
            stage: Some(1),
            ..Default::default()
        }
    }

    #[test]
    fn mirror_keeps_seeded_items_and_replaces_earlier_mirrors() {
        let first = merge_native_todo_write(
            &[seeded()],
            &json!({"todos":[{"content":"Read code","status":"completed","activeForm":"x"},
                             {"content":"Edit README","status":"in_progress"}]}),
        )
        .unwrap();
        let ids: Vec<_> = first
            .iter()
            .map(|t| (t.id.as_str(), t.status.as_str()))
            .collect();
        assert_eq!(
            ids,
            [
                ("lane-1", "pending"),
                ("todowrite-1", "completed"),
                ("todowrite-2", "in_progress")
            ]
        );
        // A later write drops what it no longer lists, keeps ids of what it
        // still lists, and closes the seeded task when it names it.
        let second = merge_native_todo_write(
            &first,
            &json!({"todos":[{"content":"Edit README","status":"completed"},
                             {"content":"Write docs","status":"completed"}]}),
        )
        .unwrap();
        let ids: Vec<_> = second
            .iter()
            .map(|t| (t.id.as_str(), t.status.as_str()))
            .collect();
        assert_eq!(ids, [("lane-1", "completed"), ("todowrite-2", "completed")]);
        assert_eq!(second[0].group.as_deref(), Some("docs"));
        assert_eq!(
            merge_native_todo_write(
                &second,
                &json!({"todos":[
            {"content":"Edit README","status":"completed"},
            {"content":"Write docs","status":"completed"}]})
            ),
            None
        );
        assert_eq!(merge_native_todo_write(&second, &json!({"plan":"x"})), None);
    }

    #[test]
    fn closing_touches_only_jcode_owned_open_items() {
        let mut todos = merge_native_todo_write(
            &[seeded()],
            &json!({"todos":[{"content":"Edit README","status":"pending"}]}),
        )
        .unwrap();
        assert!(complete_unmirrored(&mut todos));
        assert_eq!(todos[0].status, "completed");
        assert_eq!(todos[1].status, "pending");
        assert!(!complete_unmirrored(&mut todos));
    }
}

#[cfg(test)]
mod lane_sync_tests {
    use super::*;

    fn item(id: &str, status: &str, stage: Option<u32>, group: Option<&str>) -> TodoItem {
        TodoItem {
            id: id.into(),
            content: format!("task {id}"),
            status: status.into(),
            priority: "high".into(),
            stage,
            group: group.map(str::to_string),
            ..Default::default()
        }
    }

    fn coordinator() -> Vec<TodoItem> {
        vec![
            item("p1", "pending", Some(1), Some("parser")),
            item("u1", "pending", Some(1), Some("ui")),
            item("p2", "pending", Some(1), Some("parser")),
            item("r1", "pending", Some(2), Some("release")),
        ]
    }

    fn link() -> LaneLink {
        LaneLink {
            coordinator: "boss".into(),
            worker: "fox".into(),
            lane: "lane:1:parser".into(),
        }
    }

    #[test]
    fn lane_id_covers_grouped_ungrouped_and_unstaged() {
        assert_eq!(
            lane_id(&item("a", "pending", Some(2), Some("ui"))),
            "lane:2:ui"
        );
        assert_eq!(lane_id(&item("b", "pending", None, Some("ui"))), "lane::ui");
        assert_eq!(lane_id(&item("c", "pending", Some(1), None)), "lane:todo:c");
        assert_eq!(
            lane_id(&item("d", "pending", Some(1), Some("   "))),
            "lane:todo:d"
        );
    }

    #[test]
    fn merge_rejects_renaming_an_ungrouped_lane() {
        let coordinator = vec![item("x", "pending", Some(1), None)];
        let link = LaneLink {
            coordinator: "boss".into(),
            worker: "fox".into(),
            lane: "lane:todo:x".into(),
        };
        let worker = vec![item("renamed", "completed", Some(1), None)];
        assert_eq!(merge_worker_lane(&coordinator, &link, &worker), None);
    }

    #[test]
    fn worker_is_seeded_with_exactly_its_lane() {
        let seeded = lane_todos_for_worker(&coordinator(), "lane:1:parser");
        let ids: Vec<&str> = seeded.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["p1", "p2"]);
        assert!(seeded.iter().all(|t| t.assigned_to.is_none()));
    }

    #[test]
    fn canonical_worker_lane_preserves_unstaged_and_ungrouped_assignments() {
        for group in [Some("parser"), None] {
            let boss = vec![item("p1", "pending", None, group)];
            let link = LaneLink {
                lane: lane_id(&boss[0]),
                ..link()
            };
            let worker = vec![item("p1", "completed", Some(9), Some("renamed"))];
            let canonical = canonicalize_worker_lane(&boss, &link, &worker);
            assert_eq!(canonical[0].stage, None);
            assert_eq!(canonical[0].group.as_deref(), group);
            assert_eq!(canonical[0].status, "completed");
            assert_eq!(canonicalize_worker_lane(&[], &link, &worker), worker);
        }
    }

    #[test]
    fn session_local_dependencies_never_cross_lane_mirrors() {
        let mut boss = coordinator();
        boss[0].waiting_on = vec!["boss-task".into()];
        let mut worker = lane_todos_for_worker(&boss, "lane:1:parser");
        assert!(worker.iter().all(|todo| todo.waiting_on.is_empty()));
        worker[0].waiting_on = vec!["worker-task".into()];
        worker[0].status = "in_progress".into();
        let mut added = item("new", "pending", Some(1), Some("parser"));
        added.waiting_on = vec!["worker-new-task".into()];
        worker.push(added);
        let merged = merge_worker_lane(&boss, &link(), &worker).unwrap();
        assert_eq!(merged[0].waiting_on, vec!["boss-task"]);
        assert!(
            merged
                .iter()
                .find(|todo| todo.id == "new")
                .unwrap()
                .waiting_on
                .is_empty()
        );
        assert_eq!(worker[0].waiting_on, vec!["worker-task"]);
    }

    #[test]
    fn worker_edits_replace_the_lane_in_place() {
        let mut worker = lane_todos_for_worker(&coordinator(), "lane:1:parser");
        worker[0].status = "completed".into();
        worker[1].details = Some("touch src/lexer.rs".into());
        // Split a step and try to escape the lane: both get pinned back.
        let mut extra = item("p3", "pending", Some(9), Some("elsewhere"));
        extra.content = "add lexer tests".into();
        worker.push(extra);
        // Colliding id with another lane gets namespaced.
        worker.push(item("u1", "pending", None, None));
        let merged = merge_worker_lane(&coordinator(), &link(), &worker).unwrap();
        let ids: Vec<&str> = merged.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["p1", "p2", "p3", "fox:u1", "u1", "r1"]);
        for todo in &merged[..4] {
            assert_eq!(lane_id(todo), "lane:1:parser");
            assert_eq!(todo.assigned_to.as_deref(), Some("fox"));
        }
        assert_eq!(merged[0].status, "completed");
        assert_eq!(merged[1].details.as_deref(), Some("touch src/lexer.rs"));
        assert_eq!(merged[4].assigned_to, None, "other lanes untouched");
        // Same input again is a no-op.
        assert_eq!(merge_worker_lane(&merged, &link(), &worker), None);
    }

    #[test]
    fn removed_items_disappear_and_missing_lane_is_ignored() {
        let mut worker = lane_todos_for_worker(&coordinator(), "lane:1:parser");
        worker.remove(0);
        let merged = merge_worker_lane(&coordinator(), &link(), &worker).unwrap();
        assert!(merged.iter().all(|t| t.id != "p1"));
        let gone = LaneLink {
            lane: "lane:7:nothing".into(),
            ..link()
        };
        assert_eq!(merge_worker_lane(&coordinator(), &gone, &worker), None);
    }
}

/// Phase a new lane should join when the caller did not choose one: the first
/// phase that still has open work, else the last phase, else `None` (an
/// unstaged list stays unstaged).
pub fn default_phase(todos: &[TodoItem]) -> Option<u32> {
    let refs: Vec<&TodoItem> = todos.iter().collect();
    let stages = stage_layout(&refs);
    let open = |stage: &TodoStage| {
        stage
            .item_indices()
            .any(|i| !matches!(refs[i].status.as_str(), "completed" | "cancelled"))
    };
    stages
        .iter()
        .find(|stage| stage.number.is_some() && open(stage))
        .or_else(|| stages.iter().rev().find(|stage| stage.number.is_some()))
        .and_then(|stage| stage.number)
}

/// Ensure the coordinator's todo list has a lane named `lane` in `phase` for a
/// spawned worker, returning the updated list and the lane id. An existing
/// lane with that group in that phase is adopted as is; otherwise one item is
/// appended, named `title` with `details` as its body. Todo names must be
/// unique within a plan, so a `title` already in use gets a numeric suffix.
/// Every spawned worker therefore owns exactly one lane, and that lane is all
/// it syncs.
pub fn ensure_spawn_lane(
    todos: &[TodoItem],
    lane: &str,
    phase: Option<u32>,
    title: &str,
    details: Option<&str>,
    id_hint: &str,
) -> (Vec<TodoItem>, String) {
    let lane = lane.trim();
    let phase = phase.or_else(|| default_phase(todos));
    let probe = TodoItem {
        id: id_hint.to_string(),
        group: Some(lane.to_string()),
        stage: phase,
        ..Default::default()
    };
    let id = lane_id(&probe);
    if todos.iter().any(|todo| lane_id(todo) == id) {
        return (todos.to_vec(), id);
    }
    let mut todos = todos.to_vec();
    let title = title.trim();
    let base = if title.is_empty() { lane } else { title };
    let mut content = base.to_string();
    let mut suffix = 2;
    while todos.iter().any(|todo| todo.content == content) {
        content = format!("{base} ({suffix})");
        suffix += 1;
    }
    todos.push(TodoItem {
        id: id_hint.to_string(),
        content,
        status: "pending".to_string(),
        priority: "high".to_string(),
        group: Some(lane.to_string()),
        stage: phase,
        details: details
            .map(str::trim)
            .filter(|details| !details.is_empty())
            .map(str::to_string),
        ..Default::default()
    });
    (todos, id)
}

#[cfg(test)]
mod spawn_lane_tests {
    use super::*;

    fn item(id: &str, status: &str, stage: Option<u32>, group: Option<&str>) -> TodoItem {
        TodoItem {
            id: id.into(),
            content: id.into(),
            status: status.into(),
            stage,
            group: group.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn new_lane_joins_the_active_phase_by_default() {
        let todos = vec![
            item("a", "completed", Some(1), Some("x")),
            item("b", "pending", Some(2), Some("y")),
            item("c", "pending", Some(3), Some("z")),
        ];
        let (out, id) = ensure_spawn_lane(&todos, "docs", None, "Write docs", Some("README"), "s1");
        assert_eq!(id, "lane:2:docs");
        let added = out.last().unwrap();
        assert_eq!(added.stage, Some(2));
        assert_eq!(added.group.as_deref(), Some("docs"));
        assert_eq!(added.content, "Write docs");
        assert_eq!(added.details.as_deref(), Some("README"));
    }

    #[test]
    fn explicit_phase_wins_and_existing_lane_is_adopted() {
        let todos = vec![
            item("a", "pending", Some(1), Some("x")),
            item("b", "pending", Some(3), Some("docs")),
        ];
        let (out, id) = ensure_spawn_lane(&todos, "docs", Some(3), "ignored", None, "s1");
        assert_eq!(id, "lane:3:docs");
        assert_eq!(out, todos, "existing lane adopted without new items");
        let (out, id) = ensure_spawn_lane(&todos, "docs", Some(1), "New", None, "s2");
        assert_eq!(id, "lane:1:docs");
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn unstaged_list_gets_an_unstaged_lane() {
        let todos = vec![item("a", "pending", None, None)];
        let (out, id) = ensure_spawn_lane(&todos, "fix", None, "Fix it", None, "s1");
        assert_eq!(id, "lane::fix");
        assert_eq!(out.last().unwrap().stage, None);
    }

    /// Regression test (#2151): the spawn call site passes the derived
    /// label as the title. Verify that the title becomes the todo's
    /// `content` and the prompt becomes `details`.
    #[test]
    fn spawn_lane_title_becomes_content_prompt_becomes_details() {
        let todos: Vec<TodoItem> = vec![];
        let title = "fix parser error";
        let prompt = "Review the diff\nand fix the bug";
        let (out, id) = ensure_spawn_lane(&todos, "fix parser", None, title, Some(prompt), "s1");
        assert_eq!(id, "lane::fix parser");
        let added = out.last().unwrap();
        // content must be the derived label, NOT the prompt's first line.
        assert_eq!(added.content, "fix parser error");
        assert_ne!(added.content, "Review the diff");
        // details carries the full prompt.
        assert_eq!(
            added.details.as_deref(),
            Some("Review the diff\nand fix the bug")
        );
    }

    /// A label reused in another phase, or equal to an existing todo's name,
    /// must not create a duplicate name: the todo tool rejects those plans.
    #[test]
    fn spawn_lane_name_stays_unique_within_the_plan() {
        let todos = vec![item("docs", "completed", Some(1), Some("docs"))];
        let (out, id) = ensure_spawn_lane(&todos, "docs", Some(2), "docs", None, "s1");
        assert_eq!(id, "lane:2:docs");
        assert_eq!(out.last().unwrap().content, "docs (2)");
        let (out, _) = ensure_spawn_lane(&out, "docs", Some(3), "docs", None, "s2");
        assert_eq!(out.last().unwrap().content, "docs (3)");
    }
}
