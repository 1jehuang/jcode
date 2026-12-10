//! Plan throughput analysis over lanes and phases.
//!
//! The model plans with lanes and phases only. This module derives the
//! dependency graph those imply so the harness, not the model, can see how
//! much of the open work can actually run in parallel and where it piles up:
//!
//! * Items in one lane run one after another.
//! * A lane's first item waits for its `lane_after` todos when set, otherwise
//!   for every item of the previous phase (the phase barrier).
//! * `blocked_by` todo IDs add explicit edges when present.
//!
//! Every open todo costs one unit and finished todos cost nothing, so the
//! longest chain is the minimum number of sequential steps left and
//! `open / longest_chain` is the best possible parallelism.

use crate::TodoItem;
use crate::stages::{lane_group, lane_id, stage_layout};
use std::collections::HashMap;

/// Open work below this size is never flagged: small plans are fine serial.
const MIN_OPEN_FOR_FLAG: usize = 8;
/// A lane must hold at least this many open todos to count as a bottleneck.
const MIN_BOTTLENECK_LANE_OPEN: usize = 6;
/// Share of open work in one lane (percent) that counts as a bottleneck.
const BOTTLENECK_SHARE_PERCENT: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneLoad {
    pub lane_id: String,
    /// Display label: the group, or the todo content for an ungrouped lane.
    pub label: String,
    pub open: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanThroughput {
    pub open: usize,
    /// Open todos on the longest dependency chain.
    pub longest_chain: usize,
    /// Lanes with open work, heaviest first.
    pub lanes: Vec<LaneLoad>,
}

impl PlanThroughput {
    /// Best possible parallelism, in tenths, to avoid float formatting noise.
    pub fn parallelism_tenths(&self) -> usize {
        if self.longest_chain == 0 {
            return 0;
        }
        (self.open * 10 + self.longest_chain / 2) / self.longest_chain
    }

    /// The heaviest lane when it holds enough of the open work to bound
    /// throughput.
    pub fn bottleneck(&self) -> Option<&LaneLoad> {
        if self.open < MIN_OPEN_FOR_FLAG {
            return None;
        }
        self.lanes.first().filter(|lane| {
            lane.open >= MIN_BOTTLENECK_LANE_OPEN
                && lane.open * 100 >= self.open * BOTTLENECK_SHARE_PERCENT
        })
    }
}

fn is_open(todo: &TodoItem) -> bool {
    !crate::todo_status_is_completed(&todo.status) && !crate::todo_status_is_cancelled(&todo.status)
}

pub fn analyze(todos: &[TodoItem]) -> PlanThroughput {
    let refs: Vec<&TodoItem> = todos.iter().collect();
    let stages = stage_layout(&refs);
    let index_by_id: HashMap<&str, usize> = todos
        .iter()
        .enumerate()
        .map(|(index, todo)| (todo.id.as_str(), index))
        .collect();

    let mut deps: Vec<Vec<usize>> = vec![Vec::new(); todos.len()];
    let mut previous_stage: Vec<usize> = Vec::new();
    for stage in &stages {
        for lane in &stage.lanes {
            for (position, &item) in lane.items.iter().enumerate() {
                if position > 0 {
                    deps[item].push(lane.items[position - 1]);
                    continue;
                }
                match todos[item].lane_after.as_ref() {
                    Some(after) => deps[item].extend(
                        after
                            .iter()
                            .filter_map(|id| index_by_id.get(id.as_str()).copied()),
                    ),
                    None => deps[item].extend(previous_stage.iter().copied()),
                }
            }
        }
        previous_stage = stage.item_indices().collect();
    }
    for (index, todo) in todos.iter().enumerate() {
        deps[index].extend(
            todo.blocked_by
                .iter()
                .filter_map(|id| index_by_id.get(id.as_str()).copied())
                .filter(|&dep| dep != index),
        );
    }

    // Longest path by memoized DFS. A cycle (only possible through malformed
    // blocked_by edges) is cut at the revisited node instead of looping.
    let mut finish: Vec<Option<usize>> = vec![None; todos.len()];
    let mut visiting = vec![false; todos.len()];
    fn longest(
        node: usize,
        todos: &[TodoItem],
        deps: &[Vec<usize>],
        finish: &mut [Option<usize>],
        visiting: &mut [bool],
    ) -> usize {
        if let Some(done) = finish[node] {
            return done;
        }
        if visiting[node] {
            return 0;
        }
        visiting[node] = true;
        let before = deps[node]
            .iter()
            .map(|&dep| longest(dep, todos, deps, finish, visiting))
            .max()
            .unwrap_or(0);
        visiting[node] = false;
        let total = before + usize::from(is_open(&todos[node]));
        finish[node] = Some(total);
        total
    }
    let longest_chain = (0..todos.len())
        .map(|node| longest(node, todos, &deps, &mut finish, &mut visiting))
        .max()
        .unwrap_or(0);

    let mut lanes: Vec<LaneLoad> = Vec::new();
    for todo in todos.iter().filter(|todo| is_open(todo)) {
        let id = lane_id(todo);
        match lanes.iter_mut().find(|lane| lane.lane_id == id) {
            Some(lane) => lane.open += 1,
            None => lanes.push(LaneLoad {
                label: lane_group(todo).unwrap_or_else(|| todo.content.clone()),
                lane_id: id,
                open: 1,
            }),
        }
    }
    lanes.sort_by_key(|lane| std::cmp::Reverse(lane.open));

    PlanThroughput {
        open: lanes.iter().map(|lane| lane.open).sum(),
        longest_chain,
        lanes,
    }
}

/// Model-facing nudge when one lane bounds the plan's throughput, phrased in
/// lanes and phases only. `None` when the plan is balanced or small.
pub fn imbalance_nudge(todos: &[TodoItem]) -> Option<String> {
    let analysis = analyze(todos);
    let lane = analysis.bottleneck()?;
    let tenths = analysis.parallelism_tenths();
    Some(format!(
        "Plan balance: lane {} holds {} of {} open todos. Items in one lane run one after another, \
so at best about {}.{} todos can progress at a time. Move todos that do not need each other into \
separate lanes in the same phase, and set lane_owner \"worker\" on lanes a worker can run. Keep \
items in one lane only when each needs the one before it. Give each worker lane a few related \
items rather than one tiny todo.",
        serde_json::json!(lane.label),
        lane.open,
        analysis.open,
        tenths / 10,
        tenths % 10,
    ))
}

/// Compact UI row text for the pinned todo band, e.g.
/// `release gates holds 22/33 open · ~1.5 at a time`. `None` when balanced.
pub fn imbalance_row(todos: &[TodoItem]) -> Option<String> {
    let analysis = analyze(todos);
    let lane = analysis.bottleneck()?;
    let tenths = analysis.parallelism_tenths();
    Some(format!(
        "{} holds {}/{} open · ~{}.{} at a time",
        lane.label,
        lane.open,
        analysis.open,
        tenths / 10,
        tenths % 10
    ))
}

/// Emit the nudge on a todo write only when the bottleneck is new or grew, so
/// routine edits do not repeat it every call.
pub fn imbalance_nudge_on_write(previous: &[TodoItem], todos: &[TodoItem]) -> Option<String> {
    let nudge = imbalance_nudge(todos)?;
    let now = analyze(todos);
    let now_lane = now.bottleneck()?;
    let before = analyze(previous);
    let unchanged_or_better = before
        .bottleneck()
        .is_some_and(|lane| lane.lane_id == now_lane.lane_id && now_lane.open <= lane.open);
    (!unchanged_or_better).then_some(nudge)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn todo(id: &str, group: &str, stage: u32, status: &str) -> TodoItem {
        TodoItem {
            id: id.into(),
            content: id.into(),
            status: status.into(),
            group: Some(group.into()),
            stage: Some(stage),
            ..Default::default()
        }
    }

    #[test]
    fn one_heavy_lane_is_the_bottleneck() {
        let mut todos: Vec<_> = (0..10)
            .map(|i| todo(&format!("g{i}"), "release gates", 1, "pending"))
            .collect();
        todos.push(todo("x", "other", 1, "pending"));
        todos.push(todo("done", "spawned", 1, "completed"));
        let analysis = analyze(&todos);
        assert_eq!(analysis.open, 11);
        assert_eq!(analysis.longest_chain, 10);
        assert_eq!(analysis.parallelism_tenths(), 11);
        assert_eq!(analysis.bottleneck().unwrap().label, "release gates");
        let nudge = imbalance_nudge(&todos).unwrap();
        assert!(nudge.contains("lane \"release gates\" holds 10 of 11 open todos"));
        assert!(nudge.contains("about 1.1 todos"));
    }

    #[test]
    fn balanced_lanes_are_not_flagged() {
        let todos: Vec<_> = (0..12)
            .map(|i| todo(&format!("t{i}"), &format!("lane{}", i % 4), 1, "pending"))
            .collect();
        let analysis = analyze(&todos);
        assert_eq!(analysis.longest_chain, 3);
        assert_eq!(analysis.parallelism_tenths(), 40);
        assert!(imbalance_nudge(&todos).is_none());
    }

    #[test]
    fn phase_barrier_and_lane_after_shape_the_chain() {
        let mut todos = vec![
            todo("a1", "a", 1, "pending"),
            todo("b1", "b", 1, "pending"),
            todo("c2", "c", 2, "pending"),
            todo("d2", "d", 2, "pending"),
            todo("d3", "d", 2, "pending"),
        ];
        // Barrier: phase 2 waits for phase 1, chain = 1 + 2.
        assert_eq!(analyze(&todos).longest_chain, 3);
        // lane_after lets lane d skip the barrier beyond a1 only; still 3.
        for item in todos.iter_mut().filter(|t| t.group.as_deref() == Some("d")) {
            item.lane_after = Some(vec!["a1".into()]);
        }
        assert_eq!(analyze(&todos).longest_chain, 3);
        // Finishing phase 1 removes its cost from every chain.
        todos[0].status = "completed".into();
        todos[1].status = "completed".into();
        assert_eq!(analyze(&todos).longest_chain, 2);
    }

    #[test]
    fn write_nudge_fires_only_when_bottleneck_appears_or_grows() {
        let base: Vec<_> = (0..8)
            .map(|i| todo(&format!("g{i}"), "gates", 1, "pending"))
            .collect();
        assert!(imbalance_nudge_on_write(&[], &base).is_some());
        assert!(imbalance_nudge_on_write(&base, &base).is_none());
        let mut grown = base.clone();
        grown.push(todo("g9", "gates", 1, "pending"));
        assert!(imbalance_nudge_on_write(&base, &grown).is_some());
    }

    #[test]
    fn blocked_by_cycles_do_not_hang() {
        let mut a = todo("a", "x", 1, "pending");
        let mut b = todo("b", "y", 1, "pending");
        a.blocked_by = vec!["b".into()];
        b.blocked_by = vec!["a".into()];
        assert!(analyze(&[a, b]).longest_chain >= 1);
    }
}
