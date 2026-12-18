//! Mirror gateway card changes into the submitting session's normal Todo store.
use crate::todo::{self, TodoGoal, TodoItem, TodoPlan};
use jcode_serverless::gateway::LiveTurnEvent;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(serde::Serialize, serde::Deserialize)]
struct Card {
    todos: Vec<TodoItem>,
    plan: TodoPlan,
    goals: Vec<TodoGoal>,
    #[serde(default)]
    workers: BTreeMap<String, String>,
}

#[cfg(test)]
pub(crate) fn snapshot(id: &str, last: &mut Option<String>) -> Option<LiveTurnEvent> {
    snapshot_with_workers(id, last, BTreeMap::new())
}

pub(crate) fn snapshot_with_workers(
    id: &str,
    last: &mut Option<String>,
    workers: BTreeMap<String, String>,
) -> Option<LiveTurnEvent> {
    match try_snapshot(id, last, workers) {
        Ok(event) => event,
        Err(error) => {
            crate::logging::warn(&format!(
                "Unable to mirror serverless todo state: {error:#}"
            ));
            None
        }
    }
}

fn try_snapshot(
    id: &str,
    last: &mut Option<String>,
    workers: BTreeMap<String, String>,
) -> anyhow::Result<Option<LiveTurnEvent>> {
    // A gateway without a plan must not erase a pre-existing local plan.
    if last.is_none() && !todo::todos_exist(id)? {
        return Ok(None);
    }
    let card = Card {
        todos: todo::load_todos(id)?,
        plan: todo::load_plan(id)?,
        goals: todo::load_goals(id)?,
        workers,
    };
    let payload = serde_json::to_string(&card)?;
    if last.as_ref() == Some(&payload) {
        return Ok(None);
    }
    *last = Some(payload.clone());
    Ok(Some(LiveTurnEvent::Todos { payload }))
}

// Worker liveness belongs to a relay, never to the durable todo files. An older
// relay dropping after a retry must not remove its replacement's snapshot.
type LiveStatuses = BTreeMap<String, crate::protocol::SwarmLiveStatus>;

#[derive(Default, PartialEq, Eq)]
pub(crate) struct Workers {
    pub statuses: BTreeMap<String, String>,
    pub live: LiveStatuses,
}
static LIVE: Mutex<BTreeMap<String, Arc<Workers>>> = Mutex::new(BTreeMap::new());

pub(crate) struct WorkerSnapshot {
    id: String,
    workers: Arc<Workers>,
}

pub(crate) fn workers(id: &str) -> Arc<Workers> {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .map_or_else(Arc::default, Arc::clone)
}

impl WorkerSnapshot {
    /// A status-only frame needs neither a card reload nor another disk write.
    /// A delayed frame from a replaced relay cannot reclaim the session.
    pub(crate) fn update_live(&mut self, statuses: &LiveStatuses) {
        if self.workers.live == *statuses {
            return;
        }
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(current) = live.get_mut(&self.id) else {
            return;
        };
        if !Arc::ptr_eq(current, &self.workers) {
            return;
        }
        self.workers = Arc::new(Workers {
            statuses: self.workers.statuses.clone(),
            live: statuses.clone(),
        });
        *current = self.workers.clone();
        drop(live);
        notify(&self.id);
    }
}

fn notify(id: &str) {
    crate::bus::Bus::global().publish(crate::bus::BusEvent::TodoStateStored(id.to_owned()));
}

impl Drop for WorkerSnapshot {
    fn drop(&mut self) {
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if live
            .get(&self.id)
            .is_some_and(|workers| Arc::ptr_eq(workers, &self.workers))
        {
            live.remove(&self.id);
            drop(live);
            notify(&self.id);
        }
    }
}

pub(crate) fn apply(
    id: &str,
    payload: &str,
    live: &LiveStatuses,
) -> anyhow::Result<Option<WorkerSnapshot>> {
    // Never select a local filename from remote data.
    anyhow::ensure!(
        jcode_serverless::gateway::valid_session_id(id),
        "invalid session id"
    );
    let card: Card = serde_json::from_str(payload)?;
    if todo::load_plan(id)? != card.plan {
        todo::save_plan(id, &card.plan)?;
    }
    if todo::load_goals(id)? != card.goals {
        todo::save_goals(id, &card.goals)?;
    }
    if todo::load_todos(id)? != card.todos {
        todo::save_todos(id, &card.todos)?;
    }
    // An empty (including legacy) snapshot releases the relay's previous guard.
    if card.workers.is_empty() {
        return Ok(None);
    }
    let snapshot = WorkerSnapshot {
        id: id.to_owned(),
        workers: Arc::new(Workers {
            statuses: card.workers,
            live: live.clone(),
        }),
    };
    let previous = LIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(snapshot.id.clone(), snapshot.workers.clone());
    if previous.as_ref() != Some(&snapshot.workers) {
        notify(id);
    }
    Ok(Some(snapshot))
}
