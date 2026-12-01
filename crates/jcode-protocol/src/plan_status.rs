//! Purpose: Project durable plan graphs into planner-facing protocol summaries.
//! Invariants: Failed task reasons come from durable checkpoints and readiness uses the shared plan algorithms.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/plan_status.rs
//! ├── crates/jcode-plan/src/lib.rs
//! ├── external: serde [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/plan_status.rs
//! └── crates/jcode-protocol/src/lib.rs

use jcode_plan::{VersionedPlan, next_runnable_item_ids, summarize_plan_graph};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Lightweight swarm plan graph summary for planner-friendly reads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanGraphStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm_id: Option<String>,
    pub version: u64,
    pub item_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ready_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed_ids: Vec<String>,
    /// Terminal without completing: failed, stopped, or crashed items. A plan
    /// whose run "finished" with entries here did not finish cleanly, so
    /// schedulers and reports must surface these instead of reading the
    /// terminal state as success.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_ids: Vec<String>,
    /// Recorded failure reason per failed item id from its durable task
    /// progress checkpoint. Only failed items with a recorded reason appear.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub failed_reasons: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cycle_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved_dependency_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next_ready_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub newly_ready_ids: Vec<String>,
}

impl PlanGraphStatus {
    pub fn empty_for_swarm(swarm_id: impl Into<String>) -> Self {
        Self {
            swarm_id: Some(swarm_id.into()),
            version: 0,
            item_count: 0,
            ready_ids: Vec::new(),
            blocked_ids: Vec::new(),
            active_ids: Vec::new(),
            completed_ids: Vec::new(),
            failed_ids: Vec::new(),
            failed_reasons: BTreeMap::new(),
            cycle_ids: Vec::new(),
            unresolved_dependency_ids: Vec::new(),
            next_ready_ids: Vec::new(),
            newly_ready_ids: Vec::new(),
        }
    }

    pub fn from_versioned_plan(
        swarm_id: impl Into<String>,
        plan: &VersionedPlan,
        next_ready_limit: Option<usize>,
        newly_ready_ids: Vec<String>,
    ) -> Self {
        let graph = summarize_plan_graph(&plan.items);
        let failed_reasons: BTreeMap<String, String> = graph
            .failed_ids
            .iter()
            .filter_map(|id| {
                plan.task_progress
                    .get(id)
                    .and_then(|progress| progress.checkpoint_summary.clone())
                    .map(|reason| (id.clone(), reason))
            })
            .collect();
        Self {
            swarm_id: Some(swarm_id.into()),
            version: plan.version,
            item_count: plan.items.len(),
            ready_ids: graph.ready_ids,
            blocked_ids: graph.blocked_ids,
            active_ids: graph.active_ids,
            completed_ids: graph.completed_ids,
            failed_ids: graph.failed_ids,
            failed_reasons,
            cycle_ids: graph.cycle_ids,
            unresolved_dependency_ids: graph.unresolved_dependency_ids,
            next_ready_ids: next_runnable_item_ids(&plan.items, next_ready_limit),
            newly_ready_ids,
        }
    }
}
