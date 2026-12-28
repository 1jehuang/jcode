//! Mermaid flowchart source generation for a swarm plan's task DAG.
//!
//! The `jcode-tui-mermaid` stress probe (`examples/swarm_plan_stress.rs`)
//! feeds this exact output through the terminal renderer. Classification uses
//! [`summarize_plan_graph`], so labels agree with the scheduler's
//! view of ready/blocked/active/done/failed.
//!
//! This module only builds mermaid source; callers decide when to render it.

use crate::{PlanItem, summarize_plan_graph};
use std::collections::{HashMap, HashSet};

/// Max tasks drawn before the graph is truncated with a summary node.
/// Beyond this the diagram stops being readable at terminal cell sizes.
const MAX_GRAPH_NODES: usize = 30;
/// Max characters of task content shown per node label.
const MAX_LABEL_CHARS: usize = 42;
/// Max characters of the assignee suffix shown per node label.
const MAX_ASSIGNEE_CHARS: usize = 12;
/// Switch from top-down to left-right layout above this many drawn nodes.
/// TD squeezes wide graphs into horizontal slivers at terminal widths, while
/// LR stacks labels vertically where the transcript can scroll.
const LR_NODE_THRESHOLD: usize = 10;
/// Wide fan-ins (gates) and fan-outs force huge TD layouts.
const LR_FAN_THRESHOLD: usize = 4;
/// Keep deep chains vertical rather than shrinking one long horizontal row.
const LR_MAX_DEPTH: usize = 8;
/// Wrap longer chains to make use of the width of the terminal.
const CHAIN_COLUMN_HEIGHT: usize = 10;

/// Build mermaid flowchart source for a swarm plan, or `None` when the plan
/// is empty. Labels include scheduler status (done/active/failed/
/// blocked/pending), gate nodes (`*::gate`) render as diamonds, and arrows
/// or numbered `after` references identify `blocked_by` dependencies.
pub fn swarm_plan_mermaid(items: &[PlanItem]) -> Option<String> {
    if items.is_empty() {
        return None;
    }

    // Classify against the FULL plan (not just drawn nodes) with the same
    // logic the scheduler uses, so a queued task with unmet deps shows as
    // blocked rather than pending.
    let summary = summarize_plan_graph(items);
    let done: HashSet<&str> = summary.completed_ids.iter().map(String::as_str).collect();
    let failed: HashSet<&str> = summary.failed_ids.iter().map(String::as_str).collect();
    let active: HashSet<&str> = summary.active_ids.iter().map(String::as_str).collect();
    let blocked: HashSet<&str> = summary.blocked_ids.iter().map(String::as_str).collect();
    let status_of = |id: &str, status: &str| -> &'static str {
        if done.contains(id) {
            "done"
        } else if failed.contains(id) {
            "failed"
        } else if active.contains(id) {
            "active"
        } else if blocked.contains(id) {
            "blocked"
        } else {
            // Statuses outside the scheduler vocabulary (external plans can
            // inject arbitrary strings) keep their legacy visual mapping.
            match status {
                "in_progress" | "active" => "active",
                "cancelled" => "failed",
                _ => "pending",
            }
        }
    };

    // When the plan is over the cap, drop completed tasks first: they are the
    // least interesting nodes, and a long-running plan otherwise fills the
    // whole graph with finished tasks while live work gets truncated.
    let shown: Vec<&PlanItem> = if items.len() <= MAX_GRAPH_NODES {
        items.iter().collect()
    } else {
        let mut keep: Vec<usize> = (0..items.len())
            .filter(|&i| !done.contains(items[i].id.as_str()))
            .take(MAX_GRAPH_NODES)
            .collect();
        if keep.len() < MAX_GRAPH_NODES {
            for (i, item) in items.iter().enumerate() {
                if done.contains(item.id.as_str()) {
                    keep.push(i);
                    if keep.len() == MAX_GRAPH_NODES {
                        break;
                    }
                }
            }
            keep.sort_unstable();
        }
        keep.into_iter().map(|i| &items[i]).collect()
    };

    // Mermaid-safe node ids. Distinct item ids can sanitize to the same node
    // id (`a-1` and `a_1` both become `t_a_1`), which mermaid silently merges
    // last-wins; suffix collisions so every drawn task stays visible.
    let mut positions = HashMap::new();
    let mut nodes = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();
    for item in &shown {
        if positions.contains_key(item.id.as_str()) {
            // Duplicate raw item id (invalid plan, but defend anyway): the
            // first occurrence wins the id; later duplicates merge.
            continue;
        }
        let mut id = node_id(&item.id);
        if !taken.insert(id.clone()) {
            let mut n = 2usize;
            loop {
                let candidate = format!("{id}_{n}");
                if taken.insert(candidate.clone()) {
                    id = candidate;
                    break;
                }
                n += 1;
            }
        }
        positions.insert(item.id.as_str(), nodes.len());
        let status = status_of(&item.id, &item.status);
        nodes.push(PlanNode {
            id,
            status,
            label: node_label(item, status),
            gate: item.id.ends_with("::gate"),
            parents: Vec::new(),
            outside: Vec::new(),
        });
    }

    // Keep boundary links in the source. Two tasks can look identical in
    // the visible subgraph but have entirely different hidden blockers.
    for item in items {
        let to = positions.get(item.id.as_str()).copied();
        for dep in &item.blocked_by {
            let from = positions.get(dep.as_str()).copied();
            let (index, relation, other) = match (from, to) {
                (Some(a), Some(b)) => {
                    if a != b && !nodes[b].parents.contains(&a) {
                        nodes[b].parents.push(a);
                    }
                    continue;
                }
                (None, Some(b)) => (b, "needs", dep),
                (Some(a), None) => (a, "needed by", &item.id),
                (None, None) => continue,
            };
            nodes[index].outside.push((relation, other));
        }
    }
    Some(draw_plan(nodes, items.len() - shown.len()))
}

struct PlanNode<'a> {
    id: String,
    status: &'static str,
    label: String,
    gate: bool,
    parents: Vec<usize>,
    outside: Vec<(&'static str, &'a str)>,
}

fn draw_plan(mut nodes: Vec<PlanNode<'_>>, hidden: usize) -> String {
    let mut children = vec![Vec::new(); nodes.len()];
    let mut legend = String::new();
    for (i, node) in nodes.iter_mut().enumerate() {
        node.outside.sort_unstable();
        node.outside.dedup();
        for (relation, other) in &node.outside {
            legend.push_str(&format!(
                "    %% {} {relation} {other:?} (not shown)\n",
                node.id
            ));
        }
        node.parents.sort_unstable();
        for &p in &node.parents {
            children[p].push(i);
        }
    }
    let edge_count: usize = nodes.iter().map(|node| node.parents.len()).sum();
    let depths = path_depths(&nodes);
    let depth = depths.iter().copied().max().unwrap_or(1);
    let max_fan_out = children.iter().map(Vec::len).max().unwrap_or(0);
    // Multiple overlapping branches can push Form into its one-row reserve
    // layout. Draw the largest join and name the other prerequisites in the
    // labels. Unlike transitive reduction this keeps every direct dependency.
    let joins = nodes.iter().filter(|node| node.parents.len() > 1).count();
    let forks = children
        .iter()
        .filter(|children| children.len() > 1)
        .count();
    let branching = joins > 1 || forks > 1 || (forks > 0 && edge_count + 1 < nodes.len());
    let crowded = (branching && (nodes.len() >= LR_NODE_THRESHOLD || edge_count > nodes.len()))
        || (nodes.len() > LR_NODE_THRESHOLD && depth > nodes.len());
    let pack_rows = edge_count == 0 && nodes.len() > LR_NODE_THRESHOLD;
    if crowded || pack_rows {
        nodes = group_parallel_tasks(&nodes, &children, &mut legend);
    }
    let max_fan_in = nodes
        .iter()
        .map(|node| node.parents.len())
        .max()
        .unwrap_or(0);
    let hub = nodes
        .iter()
        .position(|node| node.parents.len() == max_fan_in);
    let wrap_chain = !crowded
        && depth > CHAIN_COLUMN_HEIGHT
        && depth == nodes.len()
        && edge_count + 1 == nodes.len();
    let column_height = depth.div_ceil(depth.div_ceil(CHAIN_COLUMN_HEIGHT));

    // Form stacks disconnected nodes vertically in LR, avoiding a single
    // very wide row. Keep deep chains vertical with TD instead.
    let wants_lr = nodes.len() > LR_NODE_THRESHOLD
        || max_fan_in.max(max_fan_out) > LR_FAN_THRESHOLD
        || nodes.len().saturating_sub(edge_count) > LR_FAN_THRESHOLD
        || (edge_count == 0 && nodes.len() > 1);
    let direction = if crowded || (wants_lr && depth <= LR_MAX_DEPTH) {
        "LR"
    } else {
        "TD"
    };
    let mut out = format!("flowchart {direction}\n");

    let mut arrows = String::new();
    for (i, node) in nodes.iter().enumerate() {
        let id = &node.id;
        let mut label = if crowded || pack_rows || wrap_chain {
            format!("#{} {}", i + 1, node.label)
        } else {
            node.label.clone()
        };
        let reference = (crowded && Some(i) != hub)
            || (wrap_chain && (depths[i] - 1).is_multiple_of(column_height));
        if reference && !node.parents.is_empty() {
            let numbers = node
                .parents
                .iter()
                .map(|p| format!("#{}", p + 1))
                .collect::<Vec<_>>();
            label.push_str(&format!(" (after {})", numbers.join(", ")));
        } else {
            for &parent in &node.parents {
                arrows.push_str(&format!("    {} --> {id}\n", nodes[parent].id));
            }
        }
        let (open, close) = if node.gate {
            ('{', '}')
        } else if node.status == "done" {
            ('(', ')')
        } else {
            ('[', ']')
        };
        out.push_str(&format!("    {id}{open}\"{label}\"{close}\n"));
    }

    out.push_str(&arrows);

    if hidden > 0 {
        out.push_str(&format!("    more[\"...and {hidden} more tasks\"]\n"));
        // A second, unrelated join would defeat the compact layout.
        if !crowded && let Some(last) = nodes.last() {
            out.push_str(&format!("    {} -.-> more\n", last.id));
        }
    }
    out.push_str(&legend);
    out
}

/// Only combine parallel tasks with identical status, prerequisites and
/// dependents. Every arrow into or out of a group then applies to every
/// member. Keep individual names and assignees in copyable source comments.
fn group_parallel_tasks<'a>(
    nodes: &[PlanNode<'a>],
    children: &[Vec<usize>],
    legend: &mut String,
) -> Vec<PlanNode<'a>> {
    // Leaf tasks can share a row, but a flat plan must not collapse into one
    // unbounded label. Keep all its task names visible in short rows.
    let per_row = nodes.len().div_ceil(LR_NODE_THRESHOLD);
    let mut roles = HashMap::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut group_of = Vec::new();
    for (i, node) in nodes.iter().enumerate() {
        let group = if node.gate {
            groups.len()
        } else {
            let row = if children[i].is_empty() {
                i / per_row
            } else {
                0
            };
            *roles
                .entry((node.status, &node.parents, &children[i], &node.outside, row))
                .or_insert(groups.len())
        };
        if group == groups.len() {
            groups.push(Vec::new());
        }
        groups[group].push(i);
        group_of.push(group);
    }
    let mut result = Vec::new();
    for (i, members) in groups.iter().enumerate() {
        let first = &nodes[members[0]];
        let mut parents: Vec<_> = first.parents.iter().map(|&p| group_of[p]).collect();
        parents.sort_unstable();
        parents.dedup();
        let mut label = first.label.clone();
        if members.len() > 1 {
            for &member in members {
                let task = &nodes[member];
                legend.push_str(&format!("    %% #{}: {} {}\n", i + 1, task.id, task.label));
            }
            if children[members[0]].is_empty() {
                label = members
                    .iter()
                    .map(|&m| nodes[m].label.as_str())
                    .collect::<Vec<_>>()
                    .join("  |  ");
            } else {
                label.push_str(&format!(" (+{} parallel)", members.len() - 1));
            }
        }
        result.push(PlanNode {
            id: first.id.clone(),
            status: first.status,
            gate: first.gate,
            outside: first.outside.clone(),
            label,
            parents,
        });
    }
    result
}

/// Longest path to each drawn node. Bound relaxation even for cyclic inputs.
fn path_depths(nodes: &[PlanNode<'_>]) -> Vec<usize> {
    let mut depth = vec![1; nodes.len()];
    for _ in 0..nodes.len() {
        let mut changed = false;
        for (i, node) in nodes.iter().enumerate() {
            for &p in &node.parents {
                if depth[p] + 1 > depth[i] {
                    depth[i] = depth[p] + 1;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    depth
}

/// A mermaid-safe node id derived from a plan item id.
fn node_id(raw: &str) -> String {
    let mut id: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if id.is_empty() {
        id.push('x');
    }
    // Mermaid ids must not start with a digit for some directives; prefix
    // uniformly so ids stay predictable.
    format!("t_{id}")
}

fn node_label(item: &PlanItem, status: &str) -> String {
    let content = flowchart_label(&item.content, MAX_LABEL_CHARS);
    match &item.assigned_to {
        Some(who) if !who.is_empty() => format!("{status}: {content} @{}", short_assignee(who)),
        _ => format!("{status}: {content}"),
    }
}

/// Compact an assignee for display: session ids like
/// `session_hamster_1783199147688_8fa34a84b95fe291` reduce to the friendly
/// animal name (`hamster`); anything else is truncated. Raw session ids are
/// half the label width and all look identical at a glance.
fn short_assignee(who: &str) -> String {
    let name = who
        .strip_prefix("session_")
        .and_then(|rest| rest.split('_').next())
        .filter(|name| !name.is_empty())
        .unwrap_or(who);
    flowchart_label(name, MAX_ASSIGNEE_CHARS)
}

/// Text for a double-quoted label in a generated flowchart. Keep Jcode's
/// punctuation ASCII, but retain non-ASCII names for the source fallback
/// rather than silently replacing user text with question marks.
pub fn flowchart_label(text: &str, max_chars: usize) -> String {
    let mut label = String::new();
    for ch in text.chars().take(max_chars.saturating_add(1)) {
        match ch {
            '"' => label.push('\''),
            '·' => label.push('-'),
            '…' => label.push_str("..."),
            c if c.is_control() => label.push(' '),
            c => label.push(c),
        }
    }
    if label.chars().count() > max_chars {
        let dots = "...".len().min(max_chars);
        label = label.chars().take(max_chars - dots).collect();
        label.push_str(&"..."[..dots]);
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, content: &str, status: &str, blocked_by: &[&str]) -> PlanItem {
        PlanItem {
            content: content.to_string(),
            status: status.to_string(),
            priority: "normal".to_string(),
            id: id.to_string(),
            subsystem: None,
            file_scope: Vec::new(),
            blocked_by: blocked_by.iter().map(|s| s.to_string()).collect(),
            assigned_to: None,
        }
    }

    #[test]
    fn empty_plan_yields_no_graph() {
        assert!(swarm_plan_mermaid(&[]).is_none());
    }

    #[test]
    fn graph_has_nodes_edges_and_status_labels() {
        let mut assigned = item("b-2", "carve the gallery band", "running", &["a-1"]);
        assigned.assigned_to = Some("worker-fox".to_string());
        let items = vec![
            item("a-1", "wire the bus tap", "completed", &[]),
            assigned,
            item("c-3", "run the ui tests", "queued", &["b-2"]),
        ];
        let graph = swarm_plan_mermaid(&items).expect("graph");
        assert!(graph.starts_with("flowchart TD"), "got: {graph}");
        assert!(
            graph.contains("t_a_1(\"done: wire the bus tap\")"),
            "got: {graph}"
        );
        assert!(
            graph.contains("active: carve the gallery band"),
            "got: {graph}"
        );
        assert!(graph.contains("@worker-fox"), "got: {graph}");
        assert!(
            !graph.contains("<br"),
            "labels must stay single-line: {graph}"
        );
        assert!(graph.contains("t_a_1 --> t_b_2"), "got: {graph}");
        assert!(graph.contains("t_b_2 --> t_c_3"), "got: {graph}");
        assert!(
            graph.is_ascii() && !graph.contains("classDef"),
            "got: {graph}"
        );
    }

    #[test]
    fn labels_are_sanitized_and_truncated() {
        let items = vec![item(
            "x!y",
            "a \"quoted\" [bracketed]\nmultiline label that is much longer than the cap allows here",
            "weird-status",
            &["missing-dep"],
        )];
        let graph = swarm_plan_mermaid(&items).expect("graph");
        // Double quotes and newlines are neutralized. Brackets are literal
        // inside quoted labels. An unresolvable dependency means blocked.
        assert!(
            graph.contains("t_x_y[\"blocked: a 'quoted' [bracketed] multiline"),
            "got: {graph}"
        );
        assert!(graph.contains("...\"]"), "expected truncation: {graph}");
        // Edge to an undrawn/missing dependency is dropped.
        assert!(!graph.contains("-->"), "got: {graph}");
    }

    #[test]
    fn generated_labels_keep_source_text_inside_a_single_quoted_node() {
        assert_eq!(
            flowchart_label("it's \"ready\" · go…", 42),
            "it's 'ready' - go..."
        );
        assert_eq!(flowchart_label("x\"]\nX-->Y", 42), "x'] X-->Y");
        assert_eq!(flowchart_label("作業の確認", 42), "作業の確認");
        assert_eq!(flowchart_label("作業の確認", 4), "作...");
        assert_eq!(flowchart_label("a…", 2), "..");
    }

    #[test]
    fn session_id_assignees_shorten_to_friendly_name() {
        let mut assigned = item("t1", "do the thing", "running", &[]);
        assigned.assigned_to = Some("session_hamster_1783199147688_8fa34a84b95fe291".to_string());
        let graph = swarm_plan_mermaid(&[assigned]).expect("graph");
        assert!(graph.contains(" @hamster\""), "got: {graph}");
        assert!(
            !graph.contains("8fa34a84b95fe291"),
            "raw session id leaked into label: {graph}"
        );
    }

    #[test]
    fn gate_nodes_render_as_diamonds() {
        let items = vec![
            item("work", "implement the feature", "completed", &[]),
            item("work::gate", "verify the work", "queued", &["work"]),
        ];
        let graph = swarm_plan_mermaid(&items).expect("graph");
        assert!(
            graph.contains("t_work__gate{\"pending: verify the work\"}"),
            "gate should be a diamond: {graph}"
        );
        assert!(
            graph.contains("t_work(\"done: implement the feature\")"),
            "completed tasks use rounded rectangles: {graph}"
        );
    }

    #[test]
    fn queued_items_with_unmet_deps_render_blocked() {
        let items = vec![
            item("dep", "still running", "running", &[]),
            item("waiting", "waits on dep", "queued", &["dep"]),
        ];
        let graph = swarm_plan_mermaid(&items).expect("graph");
        assert!(
            graph.contains("t_waiting[\"blocked: waits on dep\"]"),
            "dep-blocked queued item should style as blocked: {graph}"
        );
    }

    #[test]
    fn small_graphs_stay_td_large_or_wide_fan_in_switch_to_lr() {
        let small = [
            item("a", "first", "running", &[]),
            item("b", "second", "queued", &["a"]),
        ];
        assert!(
            swarm_plan_mermaid(&small)
                .expect("graph")
                .starts_with("flowchart TD"),
            "small plans keep TD"
        );

        // Large connected plan (shallow fan-out from one root) switches to LR.
        let mut large = vec![item("root", "kick off", "completed", &[])];
        large.extend(
            (0..14).map(|i| item(&format!("l{i}"), &format!("task {i}"), "queued", &["root"])),
        );
        assert!(
            swarm_plan_mermaid(&large)
                .expect("graph")
                .starts_with("flowchart LR"),
            "large plans switch to LR"
        );

        // A flat list in Form's TD layout would become a single long row.
        let flat: Vec<PlanItem> = (0..15)
            .map(|i| item(&format!("f{i}"), &format!("task {i}"), "queued", &[]))
            .collect();
        assert!(
            swarm_plan_mermaid(&flat)
                .expect("graph")
                .starts_with("flowchart LR"),
            "stack flat lists vertically"
        );

        // Large but chain-shaped (depth > LR_MAX_DEPTH): LR would render one
        // endless horizontal row, so deep chains stay TD.
        let chain: Vec<PlanItem> = (0..15usize)
            .map(|i| {
                let dep = format!("c{}", i.saturating_sub(1));
                let deps: Vec<&str> = if i == 0 { vec![] } else { vec![dep.as_str()] };
                item(&format!("c{i}"), &format!("step {i}"), "queued", &deps)
            })
            .collect();
        assert!(
            swarm_plan_mermaid(&chain)
                .expect("graph")
                .starts_with("flowchart TD"),
            "deep chains stay TD"
        );

        // 6 nodes but one gate collecting 5 deps: fan-in forces LR.
        let mut wide: Vec<PlanItem> = (0..5)
            .map(|i| item(&format!("w{i}"), &format!("task {i}"), "completed", &[]))
            .collect();
        let deps: Vec<String> = (0..5).map(|i| format!("w{i}")).collect();
        let dep_refs: Vec<&str> = deps.iter().map(String::as_str).collect();
        wide.push(item("gate", "verify all", "queued", &dep_refs));
        assert!(
            swarm_plan_mermaid(&wide)
                .expect("graph")
                .starts_with("flowchart LR"),
            "wide fan-in switches to LR"
        );
    }

    #[test]
    fn overlapping_joins_preserve_all_prerequisites_and_group_members() {
        let mut first = item("a-1", "first check", "completed", &[]);
        first.assigned_to = Some("worker-fox".into());
        let items = vec![
            first,
            item("a_1", "second check", "completed", &[]),
            item("b", "build", "running", &[]),
            item("c", "compile", "completed", &[]),
            item("test::gate", "test", "queued", &["a_1", "a-1", "b", "b"]),
            item(
                "ship::gate",
                "ship",
                "queued",
                &["a-1", "a_1", "b", "c", "test::gate"],
            ),
        ];
        let graph = swarm_plan_mermaid(&items).unwrap();
        assert_eq!(graph, swarm_plan_mermaid(&items).unwrap());
        assert!(
            graph.contains("#1 done: first check @worker-fox (+1 parallel)"),
            "{graph}"
        );
        assert!(graph.contains("%% #1: t_a_1 done: first check @worker-fox"));
        assert!(graph.contains("%% #1: t_a_1_2 done: second check"));
        assert!(graph.contains("#2 active: build"));
        assert!(graph.contains("#3 done: compile"));
        assert!(graph.contains("t_test__gate{\"#4 blocked: test (after #1, #2)\"}"));
        for parent in ["t_a_1", "t_b", "t_c", "t_test__gate"] {
            assert!(
                graph.contains(&format!("{parent} --> t_ship__gate")),
                "{graph}"
            );
        }
        assert_eq!(graph.matches(" --> ").count(), 4);
    }

    #[test]
    fn distinct_hidden_dependencies_do_not_merge_into_a_parallel_group() {
        let mut items = vec![
            item("left", "first", "queued", &["hidden-a"]),
            item("right", "second", "queued", &["hidden-b"]),
            item("check", "check", "queued", &["left", "right"]),
            item("review", "review", "queued", &["left", "right"]),
        ];
        items.extend(
            (items.len()..MAX_GRAPH_NODES).map(|i| item(&i.to_string(), "extra", "queued", &[])),
        );
        items.push(item("hidden-a", "not shown", "queued", &[]));
        items.push(item("hidden-b", "not shown", "queued", &[]));
        items.push(item("later", "follow up", "queued", &["check"]));
        let graph = swarm_plan_mermaid(&items).unwrap();
        assert!(graph.contains("#1 blocked: first"), "{graph}");
        assert!(graph.contains("#2 blocked: second"), "{graph}");
        assert!(graph.contains("%% t_left needs \"hidden-a\" (not shown)"));
        assert!(graph.contains("%% t_right needs \"hidden-b\" (not shown)"));
        assert!(graph.contains("%% t_check needed by \"later\" (not shown)"));
        assert!(graph.contains("...and 3 more tasks"));
    }

    #[test]
    fn wrapped_chain_uses_the_actual_predecessor_at_each_column_boundary() {
        let items: Vec<_> = (0..30usize)
            .rev()
            .map(|i| {
                let mut step = item(&format!("c{i}"), &format!("step {i}"), "queued", &[]);
                if i > 0 {
                    step.blocked_by.push(format!("c{}", i - 1));
                }
                step
            })
            .collect();
        let graph = swarm_plan_mermaid(&items).unwrap();
        assert!(graph.contains("step 10 (after #21)"), "{graph}");
        assert!(graph.contains("step 20 (after #11)"), "{graph}");
        assert_eq!(graph.matches(" --> ").count(), 27);
        for i in 1..30 {
            let edge = format!("t_c{} --> t_c{i}\n", i - 1);
            assert_eq!(graph.contains(&edge), i != 10 && i != 20, "{graph}");
        }
    }

    #[test]
    fn duplicate_sanitized_ids_get_suffixed_and_self_edges_drop() {
        let items = vec![
            item("a-1", "first flavor", "completed", &["a-1"]),
            item("a_1", "second flavor", "running", &["a-1"]),
        ];
        let graph = swarm_plan_mermaid(&items).expect("graph");
        assert!(
            graph.contains("t_a_1(\"done: first flavor\")"),
            "got: {graph}"
        );
        assert!(
            graph.contains("t_a_1_2[\"active: second flavor\"]"),
            "colliding sanitized id must be suffixed, not silently merged: {graph}"
        );
        assert!(
            !graph.contains("t_a_1 --> t_a_1\n"),
            "self-dependency edges must be dropped: {graph}"
        );
        assert!(graph.contains("t_a_1 --> t_a_1_2"), "got: {graph}");
    }

    #[test]
    fn oversized_plans_truncate_dropping_done_first_with_linked_summary_node() {
        // 25 completed + 15 queued: the queued (live) tasks must all survive
        // truncation, completed ones fill the remaining slots.
        let mut items: Vec<PlanItem> = (0..25)
            .map(|i| {
                item(
                    &format!("d{i}"),
                    &format!("done task {i}"),
                    "completed",
                    &[],
                )
            })
            .collect();
        items.extend(
            (0..15).map(|i| item(&format!("q{i}"), &format!("live task {i}"), "queued", &[])),
        );
        let graph = swarm_plan_mermaid(&items).expect("graph");
        assert!(graph.contains("...and 10 more tasks"), "got: {graph}");
        let visible = graph.split("    %%").next().unwrap();
        assert!(
            visible.contains("  |  "),
            "flat tasks should share short rows: {graph}"
        );
        for i in 0..15 {
            assert!(
                visible.contains(&format!("live task {i}")),
                "live task {i} must survive truncation: {graph}"
            );
        }
        assert!(
            !graph.contains("done task 20"),
            "oldest surplus done tasks are dropped: {graph}"
        );
        // The summary node is tied into the graph rather than floating.
        assert!(graph.contains("-.-> more"), "got: {graph}");
    }
}
