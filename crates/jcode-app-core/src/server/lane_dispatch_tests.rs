use super::dispatchable_lanes;
use crate::todo::TodoItem;

fn item(id: &str, stage: u32, lane: &str, owner: Option<&str>) -> TodoItem {
    TodoItem {
        id: id.to_string(),
        content: format!("task {id}"),
        status: "pending".to_string(),
        priority: "high".to_string(),
        stage: Some(stage),
        group: Some(lane.to_string()),
        lane_owner: owner.map(str::to_string),
        ..Default::default()
    }
}

#[test]
fn self_owned_lanes_never_dispatch() {
    let todos = vec![item("a", 1, "api", None), item("b", 1, "docs", None)];
    assert!(dispatchable_lanes(&todos).is_empty());
}

#[test]
fn ready_worker_lanes_in_one_phase_start_together() {
    let todos = vec![
        item("a", 1, "api", Some("worker")),
        item("b", 1, "docs", Some("worker")),
        item("c", 1, "mine", None),
    ];
    let lanes = dispatchable_lanes(&todos);
    assert_eq!(lanes.len(), 2, "{lanes:?}");
}

#[test]
fn later_phase_waits_then_unlocks_on_completion() {
    let mut todos = vec![
        item("a", 1, "api", None),
        item("b", 2, "client", Some("worker")),
    ];
    assert!(dispatchable_lanes(&todos).is_empty());
    todos[0].status = "completed".to_string();
    assert_eq!(dispatchable_lanes(&todos).len(), 1);
}

#[test]
fn explicit_dependency_unlocks_lane_early() {
    let mut consumer = item("c", 2, "client", Some("worker"));
    consumer.lane_after = Some(vec!["a".into()]);
    let mut todos = vec![
        item("a", 1, "api", None),
        item("b", 1, "api", None),
        consumer,
    ];
    assert!(dispatchable_lanes(&todos).is_empty());
    todos[0].status = "completed".to_string();
    assert_eq!(dispatchable_lanes(&todos).len(), 1);
}

#[test]
fn owned_lane_is_not_dispatched_again() {
    let mut todos = vec![
        item("a", 1, "api", Some("worker")),
        item("b", 1, "api", Some("worker")),
    ];
    assert_eq!(dispatchable_lanes(&todos).len(), 1);
    todos[0].assigned_to = Some("worker-1".into());
    todos[1].assigned_to = Some("worker-1".into());
    // Plan edits and reloads re-evaluate the saved list; the persisted owner
    // keeps the lane from getting a second worker.
    todos.push({
        let mut extra = item("x", 1, "api", Some("worker"));
        extra.assigned_to = Some("worker-1".into());
        extra
    });
    assert!(dispatchable_lanes(&todos).is_empty());
}

#[test]
fn completed_lane_is_not_dispatched() {
    let mut done = item("a", 1, "api", Some("worker"));
    done.status = "completed".into();
    assert!(dispatchable_lanes(&[done]).is_empty());
}

#[test]
fn normalize_makes_owner_lane_wide() {
    let mut todos = vec![
        item("a", 1, "api", Some("worker")),
        item("b", 1, "api", None),
        item("c", 1, "docs", Some("self")),
    ];
    crate::todo::stages::normalize_lane_owners(&mut todos);
    assert_eq!(todos[1].lane_owner.as_deref(), Some("worker"));
    assert_eq!(todos[2].lane_owner, None);
}

// Reference the pre-index selection by rescanning open members for each lane.
fn scanned_dispatch(todos: &[TodoItem]) -> Vec<String> {
    use crate::todo::stages::{lane_id, lane_requests_worker};
    super::super::swarm_todo_link::plan_items_from_todos(todos)
        .into_iter()
        .filter(|lane| lane.blocked_by.is_empty())
        .filter(|lane| {
            let mut members = todos
                .iter()
                .filter(|t| !matches!(t.status.as_str(), "completed" | "cancelled"))
                .filter(|t| lane_id(t) == lane.id);
            members.clone().any(lane_requests_worker) && members.all(|t| t.assigned_to.is_none())
        })
        .map(|lane| lane.id)
        .collect()
}

#[test]
fn dispatch_matches_scan_across_lane_edits() {
    let worker = Some("worker");
    let mut todos = vec![
        item("source", 1, "source", None),
        item("local", 1, "shared", Some("self")),
        item("remote", 1, "shared", worker),
        item("first", 2, "shared", worker),
        item("next", 2, "shared", worker),
        item("paused", 1, "waiting", worker),
    ];
    todos[3].status = "completed".into();
    todos[3].assigned_to = Some("previous".into());
    todos[5].waiting_on = vec!["background".into()];
    for status in ["pending", "cancelled", "completed"] {
        todos[0].status = status.into();
        for dependency in ["source", "missing"] {
            todos[3].lane_after = Some(vec![dependency.into()]);
            for assigned in [None, Some(1), Some(2), Some(4)] {
                for i in [1, 2, 4] {
                    todos[i].assigned_to = (assigned == Some(i)).then(|| "active".into());
                }
                assert_eq!(
                    dispatchable_lanes(&todos),
                    scanned_dispatch(&todos),
                    "{status} {dependency} assigned={assigned:?}"
                );
            }
        }
    }
}

#[test]
fn wide_dispatch_matches_scan_in_order() {
    use std::time::Instant;
    let todos: Vec<_> = (0..600)
        .map(|i| {
            let lane = format!("lane-{}", i % 300);
            let mut todo = item(&i.to_string(), 1, &lane, (i >= 300).then_some("worker"));
            if i < 300 && i % 7 == 0 {
                todo.assigned_to = Some("active".into());
            }
            todo
        })
        .collect();
    let start = Instant::now();
    let expected = scanned_dispatch(&todos);
    let scanned = start.elapsed();
    let start = Instant::now();
    let actual = dispatchable_lanes(&todos);
    eprintln!("600 tasks: scan={scanned:?} indexed={:?}", start.elapsed());
    assert_eq!(actual, expected);
}
