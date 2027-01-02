//! Todo persistence plus a re-export of the shared pure policy in
//! `jcode-todo-policy`, so existing `crate::todo::*` callers are unchanged.

use crate::storage;
use anyhow::Result;
use std::path::PathBuf;

pub use jcode_todo_policy::*;

mod poke_guard;
pub use poke_guard::{AutoPokeGuard, TOOL_FREE_POKE_NOTICE};

use jcode_todo_policy::store::{TodoFile, TodoReviewState, todo_file_path};

#[cfg(test)]
const TODO_LONG_SESSION_REVIEW_AFTER: chrono::Duration =
    chrono::Duration::seconds(jcode_todo_policy::store::LONG_SESSION_REVIEW_AFTER_SECS);

fn todo_state_path(session_id: &str, file: TodoFile) -> Result<PathBuf> {
    Ok(todo_file_path(&storage::jcode_dir()?, session_id, file))
}

/// Move the todo view with the conversation, but not the parent's live links.
/// Background waits and worker assignments point at process-owned tasks and
/// session ids that the fork cannot resume.
pub fn copy_fork_todo_state(parent_session_id: &str, child_session_id: &str) -> anyhow::Result<()> {
    let _writer =
        crate::storage::guard_sidecar_write(&crate::storage::jcode_dir()?, child_session_id)?;
    let mut todos = load_todos(parent_session_id)?;
    for todo in &mut todos {
        todo.waiting_on.clear();
        todo.waiting_reason = None;
        todo.assigned_to = None;
    }
    for ((_, source), (_, dest)) in fork_sidecars(parent_session_id)?
        .into_iter()
        .zip(fork_sidecars(child_session_id)?)
    {
        if source.is_file() {
            if let Some(dir) = dest.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::copy(source, dest)?;
        }
    }
    // Publish and refresh the indexed title only once all metadata is visible.
    save_todos(child_session_id, &todos)
}

/// Durable todo metadata for forks and cloud transport. Never copy lane links.
pub fn fork_sidecars(session_id: &str) -> Result<[(&'static str, PathBuf); 5]> {
    let home = storage::jcode_dir()?;
    let path = |file| todo_file_path(&home, session_id, file);
    Ok([
        ("todo-plan.json", path(TodoFile::Plan)),
        ("todo-goals.json", path(TodoFile::Goals)),
        ("todo-review.json", path(TodoFile::ReviewState)),
        ("todo-observations.json", path(TodoFile::GateObservations)),
        (
            "todo-cancellations.json",
            store::cancellation_path(&home, session_id)?,
        ),
    ])
}

pub fn load_todos(session_id: &str) -> Result<Vec<TodoItem>> {
    let path = todo_path(session_id)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    storage::read_json(&path).or_else(|_| Ok(Vec::new()))
}

// UI snapshots tolerate decode failures, but an edit must never interpret a
// damaged plan as an invitation to replace it with a single new lane.
fn load_for_update(session_id: &str) -> Result<Vec<TodoItem>> {
    let path = todo_path(session_id)?;
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    storage::read_json(&path)
}

pub fn todos_exist(session_id: &str) -> Result<bool> {
    Ok(todo_path(session_id)?.exists())
}

/// One writer per swarm, including workers replacing their own lane. Atomic
/// JSON renames alone do not protect a read-modify-write, and locking the
/// replaced file would leave the next reader locking a different inode.
/// Only hold this across synchronous store operations, never a launch or await.
pub struct TodoWrite<'a> {
    session_id: &'a str,
    _lock: std::fs::File,
}

impl<'a> TodoWrite<'a> {
    pub fn lock(session_id: &'a str) -> Result<Self> {
        let links = load_lane_links(session_id)?;
        let owner = links
            .iter()
            .find(|link| link.worker == session_id)
            .map_or(session_id, |link| link.coordinator.as_str());
        let dir = storage::jcode_dir()?.join("todos");
        storage::ensure_dir(&dir)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(todo_path(owner)?.with_extension("lock"))?;
        lock.lock()?;
        Ok(Self {
            session_id,
            _lock: lock,
        })
    }

    pub fn load(&self) -> Result<Vec<TodoItem>> {
        load_for_update(self.session_id)
    }

    pub fn save(&self, todos: &[TodoItem]) -> Result<()> {
        self.persist(todos, None)
    }

    /// A spawn adds tasks or assigns ownership in exactly one lane. Avoid
    /// scanning the full plan and reading a worker file for every old lane.
    pub fn save_lane(&self, todos: &[TodoItem], lane: &str) -> Result<()> {
        self.persist(todos, Some(lane))
    }

    fn persist(&self, todos: &[TodoItem], lane: Option<&str>) -> Result<()> {
        let mut links = load_lane_links(self.session_id)?;
        if let Some(lane) = lane {
            links.retain(|link| link.worker == self.session_id || link.lane == lane);
        }
        let canonical;
        let todos = if links.iter().any(|link| link.worker == self.session_id) {
            canonical =
                store::canonicalize_worker_todos(&storage::jcode_dir()?, self.session_id, todos);
            &canonical[..]
        } else {
            todos
        };
        write_todos(self.session_id, todos)?;
        sync_lanes_after_save(self.session_id, todos, &links);
        Ok(())
    }

    pub fn link_worker(&self, worker: &str, lane: &str) -> Result<Vec<TodoItem>> {
        link_worker_lane_locked(self.session_id, worker, lane)
    }
}

/// Save a session's todos and mirror the change across any swarm lane links.
pub fn save_todos(session_id: &str, todos: &[TodoItem]) -> Result<()> {
    TodoWrite::lock(session_id)?.save(todos)
}

/// Save without lane mirroring (used by the mirror itself).
fn write_todos(session_id: &str, todos: &[TodoItem]) -> Result<()> {
    let _writer = crate::storage::guard_sidecar_write(&crate::storage::jcode_dir()?, session_id)?;
    let path = todo_path(session_id)?;
    storage::write_json_fast(&path, todos)?;
    publish_stored(session_id);
    if let Err(error) = crate::recent_session_index::refresh_todo_title(session_id) {
        crate::logging::warn(&format!(
            "Failed to refresh indexed todo title for {session_id}: {error}"
        ));
    }
    Ok(())
}

fn todo_path(session_id: &str) -> Result<PathBuf> {
    todo_state_path(session_id, TodoFile::Todos)
}

fn todo_review_path(session_id: &str) -> Result<PathBuf> {
    todo_state_path(session_id, TodoFile::ReviewState)
}

/// Record the beginning of a fresh todo cycle without exposing timing metadata
/// through the model-facing todo payload. Replacing a fully completed list with
/// new open work starts a new cycle; ordinary edits retain the original clock.
pub fn update_todo_review_cycle(
    session_id: &str,
    previous: &[TodoItem],
    incoming: &[TodoItem],
) -> Result<()> {
    let _writer = crate::storage::guard_sidecar_write(&crate::storage::jcode_dir()?, session_id)?;
    if incoming.is_empty() {
        return Ok(());
    }
    let path = todo_review_path(session_id)?;
    let previous_complete = !previous.is_empty()
        && previous
            .iter()
            .all(|todo| todo.status.eq_ignore_ascii_case("completed"));
    let incoming_has_open = incoming
        .iter()
        .any(|todo| !todo.status.eq_ignore_ascii_case("completed"));
    if !path.exists() || (previous_complete && incoming_has_open) {
        storage::write_json_fast(
            &path,
            &TodoReviewState {
                cycle_started_at: chrono::Utc::now(),
                review_delivered: false,
            },
        )?;
    }
    Ok(())
}

/// Atomically decide and mark whether the one-shot long-session assessment
/// review is due. Marking before queueing prevents reloads from duplicating it.
pub fn take_long_session_review_if_due(session_id: &str) -> Result<bool> {
    let _writer = crate::storage::guard_sidecar_write(&crate::storage::jcode_dir()?, session_id)?;
    let path = todo_review_path(session_id)?;
    if !path.exists() {
        return Ok(false);
    }
    let mut state: TodoReviewState = storage::read_json(&path)?;
    if !state.is_due(chrono::Utc::now()) {
        return Ok(false);
    }
    state.review_delivered = true;
    storage::write_json_fast(&path, &state)?;
    Ok(true)
}

/// Goal-level assessments live beside the todo list in a separate file so the
/// todo list format (a bare `Vec<TodoItem>` array) stays readable by every
/// existing consumer.
pub fn load_goals(session_id: &str) -> Result<Vec<TodoGoal>> {
    let path = goals_path(session_id)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    storage::read_json(&path).or_else(|_| Ok(Vec::new()))
}

/// Summary of a session's persisted todo state for picker display and search.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SessionTodoSummary {
    pub title: Option<String>,
    pub user_intention: Option<String>,
    pub todo_statuses: Vec<String>,
}

/// Load todo state for a session once and derive its title hint, user intention,
/// and non-cancelled todo statuses.
pub fn load_session_todo_summary(session_id: &str) -> SessionTodoSummary {
    let todos = load_todos(session_id).unwrap_or_default();
    let plan = load_plan(session_id).unwrap_or_default();
    let title = derive_session_title(&todos, &plan);
    let user_intention = plan
        .user_intention
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let todo_statuses = todos
        .into_iter()
        .filter(|todo| !todo_status_is_cancelled(&todo.status))
        .map(|todo| todo.status)
        .collect();
    SessionTodoSummary {
        title,
        user_intention,
        todo_statuses,
    }
}

/// Load todo state for a session and derive its best title hint.
pub fn load_session_title(session_id: &str) -> Option<String> {
    let todos = load_todos(session_id).ok()?;
    let plan = load_plan(session_id).unwrap_or_default();
    derive_session_title(&todos, &plan)
}

pub fn save_goals(session_id: &str, goals: &[TodoGoal]) -> Result<()> {
    let _writer = crate::storage::guard_sidecar_write(&crate::storage::jcode_dir()?, session_id)?;
    let path = goals_path(session_id)?;
    storage::write_json_fast(&path, goals)?;
    publish_stored(session_id);
    Ok(())
}

/// Tell client connections that this session's stored todo state changed, so
/// they push a snapshot instead of each window polling for one.
fn publish_stored(session_id: &str) {
    crate::bus::Bus::global().publish(crate::bus::BusEvent::TodoStateStored(
        session_id.to_string(),
    ));
}

fn goals_path(session_id: &str) -> Result<PathBuf> {
    todo_state_path(session_id, TodoFile::Goals)
}

/// The plan-level intent assessment lives in its own file beside the todo list
/// and per-group goals, so each format stays independently readable.
pub fn load_plan(session_id: &str) -> Result<TodoPlan> {
    let path = plan_path(session_id)?;
    if !path.exists() {
        return Ok(TodoPlan::default());
    }
    storage::read_json(&path).or_else(|_| Ok(TodoPlan::default()))
}

pub fn save_plan(session_id: &str, plan: &TodoPlan) -> Result<()> {
    let _writer = crate::storage::guard_sidecar_write(&crate::storage::jcode_dir()?, session_id)?;
    let path = plan_path(session_id)?;
    storage::write_json_fast(&path, plan)?;
    publish_stored(session_id);
    if let Err(error) = crate::recent_session_index::refresh_todo_title(session_id) {
        crate::logging::warn(&format!(
            "Failed to refresh indexed todo title for {session_id}: {error}"
        ));
    }
    Ok(())
}

fn plan_path(session_id: &str) -> Result<PathBuf> {
    todo_state_path(session_id, TodoFile::Plan)
}

/// Deferred quality-check observations for the current turn.
///
/// Kept in its own file for the same reason goals and plan are: each format
/// stays independently readable. This one is turn-scoped rather than durable,
/// cleared once the digest has been delivered.
pub fn load_gate_observations(session_id: &str) -> Result<Vec<GateObservation>> {
    let path = gate_observations_path(session_id)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    storage::read_json(&path).or_else(|_| Ok(Vec::new()))
}

pub fn save_gate_observations(session_id: &str, observations: &[GateObservation]) -> Result<()> {
    let _writer = crate::storage::guard_sidecar_write(&crate::storage::jcode_dir()?, session_id)?;
    let path = gate_observations_path(session_id)?;
    storage::write_json_fast(&path, observations)
}

/// Append this write's observations, capped so a very long iterative turn
/// cannot grow the file without bound. The digest collapses repeats anyway, so
/// dropping the oldest entries past the cap costs no information the reminder
/// would have used.
pub fn append_gate_observations(session_id: &str, new: &[GateObservation]) -> Result<()> {
    if new.is_empty() {
        return Ok(());
    }
    let mut observations = load_gate_observations(session_id).unwrap_or_default();
    observations.extend(new.iter().cloned());
    if observations.len() > MAX_GATE_OBSERVATIONS {
        let excess = observations.len() - MAX_GATE_OBSERVATIONS;
        observations.drain(0..excess);
    }
    save_gate_observations(session_id, &observations)
}

pub fn clear_gate_observations(session_id: &str) -> Result<()> {
    let path = gate_observations_path(session_id)?;
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

/// Upper bound on retained observations per turn.
const MAX_GATE_OBSERVATIONS: usize = 256;

fn gate_observations_path(session_id: &str) -> Result<PathBuf> {
    todo_state_path(session_id, TodoFile::GateObservations)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent_observation(state: Option<IntentUnderstanding>) -> GateObservation {
        GateObservation {
            kind: GateObservationKind::IntentUnderstanding,
            group: None,
            state: state.map(|state| state.as_str().to_string()),
        }
    }

    fn loop_observation(group: Option<&str>, state: Option<FeedbackLoopState>) -> GateObservation {
        GateObservation {
            kind: GateObservationKind::ClosedFeedbackLoop,
            group: group.map(str::to_string),
            state: state.map(|state| state.as_str().to_string()),
        }
    }

    #[test]
    fn gate_observations_round_trip_and_clear() {
        let _guard = crate::storage::lock_test_env();
        let previous_home = jcode_env::var_os("JCODE_HOME");
        let dir = tempfile::TempDir::new().expect("tempdir");
        crate::env::set_var("JCODE_HOME", dir.path());

        let session = "gate-observation-round-trip";
        assert!(
            load_gate_observations(session)
                .expect("load empty")
                .is_empty()
        );
        append_gate_observations(
            session,
            &[intent_observation(Some(IntentUnderstanding::Partial))],
        )
        .expect("append");
        append_gate_observations(
            session,
            &[loop_observation(
                Some("perf"),
                Some(FeedbackLoopState::Strong),
            )],
        )
        .expect("append");
        let stored = load_gate_observations(session).expect("load");
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].kind, GateObservationKind::IntentUnderstanding);
        assert_eq!(stored[1].group.as_deref(), Some("perf"));

        clear_gate_observations(session).expect("clear");
        assert!(load_gate_observations(session).expect("reload").is_empty());
        // Clearing an absent log is not an error, since the digest path clears
        // unconditionally.
        clear_gate_observations(session).expect("clear again");

        match previous_home {
            Some(value) => crate::env::set_var("JCODE_HOME", value),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }

    /// A very long turn must not grow the log without bound. Repeats collapse in
    /// the digest anyway, so dropping the oldest costs nothing it would report.
    #[test]
    fn gate_observation_log_is_capped() {
        let _guard = crate::storage::lock_test_env();
        let previous_home = jcode_env::var_os("JCODE_HOME");
        let dir = tempfile::TempDir::new().expect("tempdir");
        crate::env::set_var("JCODE_HOME", dir.path());

        let session = "gate-observation-cap";
        let batch: Vec<GateObservation> = (0..MAX_GATE_OBSERVATIONS + 50)
            .map(|_| intent_observation(Some(IntentUnderstanding::Partial)))
            .collect();
        append_gate_observations(session, &batch).expect("append");
        assert_eq!(
            load_gate_observations(session).expect("load").len(),
            MAX_GATE_OBSERVATIONS
        );

        match previous_home {
            Some(value) => crate::env::set_var("JCODE_HOME", value),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }

    fn todo(content: &str, status: &str, group: Option<&str>) -> TodoItem {
        TodoItem {
            content: content.to_string(),
            status: status.to_string(),
            priority: "high".to_string(),
            id: content.to_ascii_lowercase().replace(' ', "-"),
            group: group.map(str::to_string),
            lane_after: None,
            lane_owner: None,
            confidence: None,
            completion_confidence: None,
            confidence_history: Vec::new(),
            blocked_by: Vec::new(),
            requires_user_auth: None,
            waiting_reason: None,
            waiting_on: Vec::new(),
            assigned_to: None,
            stage: None,
            details: None,
        }
    }

    #[test]
    fn long_session_review_is_private_durable_and_one_shot() {
        let _guard = storage::lock_test_env();
        let previous_home = jcode_env::var_os("JCODE_HOME");
        let dir = tempfile::TempDir::new().expect("tempdir");
        crate::env::set_var("JCODE_HOME", dir.path());
        let session = "long-review-one-shot";
        let todos = vec![todo("work", "in_progress", Some("ship"))];

        update_todo_review_cycle(session, &[], &todos).expect("start cycle");
        assert!(!take_long_session_review_if_due(session).expect("fresh cycle"));

        let path = todo_review_path(session).expect("review path");
        storage::write_json_fast(
            &path,
            &TodoReviewState {
                cycle_started_at: chrono::Utc::now()
                    - TODO_LONG_SESSION_REVIEW_AFTER
                    - chrono::Duration::seconds(1),
                review_delivered: false,
            },
        )
        .expect("age cycle");
        assert!(take_long_session_review_if_due(session).expect("due review"));
        assert!(!take_long_session_review_if_due(session).expect("one shot"));
        assert!(!TODO_LONG_SESSION_REVIEW_MESSAGE.contains("30"));
        assert!(
            !TODO_LONG_SESSION_REVIEW_MESSAGE
                .to_ascii_lowercase()
                .contains("threshold")
        );
        assert!(is_auto_poke_message(TODO_LONG_SESSION_REVIEW_MESSAGE));

        match previous_home {
            Some(value) => crate::env::set_var("JCODE_HOME", value),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }

    #[test]
    fn plan_intent_fields_round_trip_through_storage() {
        let _guard = crate::storage::lock_test_env();
        let previous_home = jcode_env::var_os("JCODE_HOME");
        let dir = tempfile::TempDir::new().expect("tempdir");
        crate::env::set_var("JCODE_HOME", dir.path());

        let plan = TodoPlan {
            user_intention: Some("Preserve why the user requested the work".to_string()),
            understands_user_intent: Some(IntentUnderstanding::Clear),
            ..Default::default()
        };
        save_plan("user-intention-round-trip", &plan).expect("save plan");
        let stored =
            std::fs::read_to_string(plan_path("user-intention-round-trip").expect("plan path"))
                .expect("read stored plan");
        assert!(stored.contains("\"understands_user_intent\""));
        assert!(!stored.contains("\"alignment_score\""));
        assert!(!stored.contains("\"user_intention_alignment\""));

        let loaded = load_plan("user-intention-round-trip").expect("load plan");
        assert_eq!(loaded, plan);

        match previous_home {
            Some(value) => crate::env::set_var("JCODE_HOME", value),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }
}

// ---------------------------------------------------------------------------
// Swarm lane sync
//
// A launched lane is owned by one worker. The worker's own todo list *is* the
// lane: it is seeded from the coordinator's lane todos, and every save on
// either side mirrors into the other (last save wins). Links are stored on
// both sessions so either save can find its counterpart without the swarm
// server's in-memory state.
// ---------------------------------------------------------------------------

// A worker with unreadable metadata must not choose an independent lock or
// overwrite the coordinator's other links. Hosted session IDs can contain ':'.
fn load_lane_links(session_id: &str) -> Result<Vec<stages::LaneLink>> {
    let is_component =
        |id: &str| std::path::Path::new(id).file_name() == Some(std::ffi::OsStr::new(id));
    anyhow::ensure!(is_component(session_id), "Invalid todo session ID");
    let path = todo_state_path(session_id, TodoFile::LaneLinks)?;
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let links: Vec<stages::LaneLink> = storage::read_json(&path)?;
    anyhow::ensure!(
        links
            .iter()
            .all(|l| is_component(&l.coordinator) && is_component(&l.worker)),
        "Invalid todo lane link"
    );
    Ok(links)
}

fn save_lane_links(session_id: &str, links: &[stages::LaneLink]) -> Result<()> {
    let _writer = crate::storage::guard_sidecar_write(&crate::storage::jcode_dir()?, session_id)?;
    storage::write_json_fast(&todo_state_path(session_id, TodoFile::LaneLinks)?, links)
}

/// Give `worker` ownership of `lane` from `coordinator`'s todo list: seed the
/// worker's todos with the lane and record the link on both sides. Returns the
/// seeded todos (empty when the lane no longer exists).
pub fn link_worker_lane(coordinator: &str, worker: &str, lane: &str) -> Result<Vec<TodoItem>> {
    TodoWrite::lock(coordinator)?.link_worker(worker, lane)
}

fn link_worker_lane_locked(coordinator: &str, worker: &str, lane: &str) -> Result<Vec<TodoItem>> {
    anyhow::ensure!(
        coordinator != worker,
        "A coordinator cannot own its own worker link"
    );
    let seeded = stages::lane_todos_for_worker(&load_for_update(coordinator)?, lane);
    if seeded.is_empty() {
        return Ok(seeded);
    }
    let link = stages::LaneLink {
        coordinator: coordinator.to_string(),
        worker: worker.to_string(),
        lane: lane.to_string(),
    };
    // Stage the worker first. A failed seed must not displace the current
    // owner in the coordinator's link index.
    let mut root_links = load_lane_links(coordinator)?;
    let mut worker_links = load_lane_links(worker)?;
    root_links.retain(|old| {
        !(old.coordinator == coordinator && (old.lane == lane || old.worker == worker))
    });
    worker_links.retain(|old| old.worker != worker);
    worker_links.push(link.clone());
    root_links.push(link);
    write_todos(worker, &seeded)?;
    save_lane_links(worker, &worker_links)?;
    save_lane_links(coordinator, &root_links)?;
    Ok(seeded)
}

/// Mirror a just-saved todo list across its lane links. A worker's save
/// rewrites its lane in the coordinator's list; a coordinator's save reseeds
/// each linked worker whose lane changed. Writes go through [`write_todos`],
/// so mirroring never echoes back.
fn sync_lanes_after_save(session_id: &str, todos: &[TodoItem], links: &[stages::LaneLink]) {
    for link in links {
        // A retired worker may still have its old local link. Its final save
        // must not take the lane back from the replacement.
        let other = if link.worker == session_id {
            &link.coordinator
        } else {
            &link.worker
        };
        match load_lane_links(other) {
            Ok(peers) if peers.contains(link) => {}
            Ok(_) => continue,
            Err(error) => {
                crate::logging::warn(&format!("Cannot check todo lane ownership: {error}"));
                continue;
            }
        }
        let result = if link.worker == session_id {
            load_for_update(&link.coordinator).and_then(|coordinator_todos| {
                match stages::merge_worker_lane(&coordinator_todos, link, todos) {
                    Some(merged) => {
                        write_todos(&link.coordinator, &merged)?;
                        publish_todos(&link.coordinator, merged);
                        Ok(())
                    }
                    None => Ok(()),
                }
            })
        } else if link.coordinator == session_id {
            let mut lane = stages::lane_todos_for_worker(todos, &link.lane);
            load_for_update(&link.worker).and_then(|current| {
                for todo in &mut lane {
                    (todo.waiting_on, todo.waiting_reason) = current
                        .iter()
                        .find(|old| old.id == todo.id)
                        .map(|old| (old.waiting_on.clone(), old.waiting_reason.clone()))
                        .unwrap_or_default();
                }
                // A stale link must never clear a worker that has moved to another lane.
                if current == lane
                    || (lane.is_empty()
                        && current
                            .iter()
                            .any(|item| stages::lane_id(item) != link.lane))
                {
                    return Ok(());
                }
                write_todos(&link.worker, &lane)?;
                let summary = lane_change_summary(&current, &lane);
                publish_todos(&link.worker, lane);
                crate::bus::Bus::global().publish(crate::bus::BusEvent::LaneEdited(
                    crate::bus::LaneEdited {
                        coordinator: link.coordinator.clone(),
                        worker: link.worker.clone(),
                        lane: link.lane.clone(),
                        summary,
                    },
                ));
                Ok(())
            })
        } else {
            Ok(())
        };
        if let Err(error) = result {
            crate::logging::warn(&format!(
                "lane sync {} -> {}: {error}",
                session_id, link.lane
            ));
        }
    }
}

/// Let live views (swarm strip, pinned todos, plan resync) see a mirrored
/// rewrite exactly like a direct todo-tool save.
fn publish_todos(session_id: &str, todos: Vec<TodoItem>) {
    crate::bus::Bus::global().publish(crate::bus::BusEvent::TodoUpdated(crate::bus::TodoEvent {
        session_id: session_id.to_string(),
        todos,
    }));
}

/// One-line description of how the coordinator changed a worker's lane.
pub fn lane_change_summary(before: &[TodoItem], after: &[TodoItem]) -> String {
    let mut parts = Vec::new();
    let added: Vec<&str> = after
        .iter()
        .filter(|todo| !before.iter().any(|old| old.id == todo.id))
        .map(|todo| todo.content.as_str())
        .collect();
    let removed: Vec<&str> = before
        .iter()
        .filter(|todo| !after.iter().any(|new| new.id == todo.id))
        .map(|todo| todo.content.as_str())
        .collect();
    let changed: Vec<&str> = after
        .iter()
        .filter(|todo| {
            before
                .iter()
                .find(|old| old.id == todo.id)
                .is_some_and(|old| old != *todo)
        })
        .map(|todo| todo.content.as_str())
        .collect();
    for (label, items) in [("added", added), ("removed", removed), ("changed", changed)] {
        if !items.is_empty() {
            parts.push(format!("{label}: {}", items.join(", ")));
        }
    }
    if parts.is_empty() {
        "reordered".to_string()
    } else {
        parts.join("; ")
    }
}

#[cfg(test)]
mod lane_sync_tests {
    use super::*;

    fn laned(id: &str, stage: u32, group: &str) -> TodoItem {
        TodoItem {
            id: id.into(),
            content: format!("task {id}"),
            status: "pending".into(),
            priority: "high".into(),
            stage: Some(stage),
            group: Some(group.into()),
            ..Default::default()
        }
    }

    #[test]
    fn lane_change_summary_names_added_removed_and_changed() {
        let a = laned("a", 1, "g");
        let mut b = laned("b", 1, "g");
        let c = laned("c", 1, "g");
        let before = vec![a.clone(), b.clone()];
        b.status = "completed".into();
        let after = vec![b, c];
        assert_eq!(
            lane_change_summary(&before, &after),
            "added: task c; removed: task a; changed: task b"
        );
        assert_eq!(lane_change_summary(&before, &before), "reordered");
    }

    #[test]
    fn launched_lane_mirrors_both_ways_through_real_todo_files() {
        let _guard = crate::storage::lock_test_env();
        let previous_home = jcode_env::var_os("JCODE_HOME");
        let dir = tempfile::tempdir().unwrap();
        crate::env::set_var("JCODE_HOME", dir.path());

        let boss = "session_boss_1";
        let fox = "session_fox_2";
        let mut initial = vec![
            laned("p1", 1, "parser"),
            laned("u1", 1, "ui"),
            laned("p2", 1, "parser"),
        ];
        initial[0].waiting_on = vec!["boss-task".into()];
        save_todos(boss, &initial).unwrap();

        // Seeding: the worker's todo list becomes exactly its lane.
        let seeded = link_worker_lane(boss, fox, "lane:1:parser").unwrap();
        assert_eq!(seeded.len(), 2);
        assert_eq!(load_todos(fox).unwrap(), seeded);
        assert!(seeded.iter().all(|todo| todo.waiting_on.is_empty()));

        // Worker edits flow back to the coordinator, in place, tagged.
        let mut mine = load_todos(fox).unwrap();
        mine[0].status = "completed".into();
        mine[1].status = "in_progress".into();
        mine[0].waiting_on = vec!["fox-task-1".into()];
        mine[1].waiting_on = vec!["fox-task-2".into()];
        mine.push(TodoItem {
            id: "p3".into(),
            content: "add lexer tests".into(),
            status: "pending".into(),
            priority: "high".into(),
            requires_user_auth: None,
            waiting_reason: None,
            waiting_on: vec!["fox-new-task".into()],
            ..Default::default()
        });
        save_todos(fox, &mine).unwrap();
        let boss_view = load_todos(boss).unwrap();
        let ids: Vec<&str> = boss_view.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["p1", "p2", "p3", "u1"]);
        assert_eq!(boss_view[0].status, "completed");
        assert_eq!(boss_view[0].waiting_on, vec!["boss-task"]);
        assert!(
            boss_view[1..3]
                .iter()
                .all(|todo| todo.waiting_on.is_empty())
        );
        assert_eq!(boss_view[2].group.as_deref(), Some("parser"));
        assert!(
            boss_view[..3]
                .iter()
                .all(|t| t.assigned_to.as_deref() == Some(fox))
        );

        // Coordinator edits to the lane reach the worker (last save wins).
        let mut edited = load_todos(boss).unwrap();
        edited[2].content = "add lexer + parser tests".into();
        edited[3].status = "completed".into(); // other lane: worker unaffected
        edited.swap(0, 1); // references must follow IDs, not list positions
        save_todos(boss, &edited).unwrap();
        let worker_view = load_todos(fox).unwrap();
        assert_eq!(worker_view.len(), 3);
        assert_eq!(worker_view[2].content, "add lexer + parser tests");
        assert!(worker_view.iter().all(|t| t.id != "u1"));
        for (id, dependency) in [
            ("p1", "fox-task-1"),
            ("p2", "fox-task-2"),
            ("p3", "fox-new-task"),
        ] {
            assert_eq!(
                worker_view
                    .iter()
                    .find(|todo| todo.id == id)
                    .unwrap()
                    .waiting_on,
                vec![dependency]
            );
        }
        // No echo: the coordinator list is exactly what it saved.
        assert_eq!(load_todos(boss).unwrap(), edited);
        assert_eq!(
            lane_change_summary(&mine, &worker_view),
            "changed: add lexer + parser tests"
        );

        // Withdrawing the entire lane must clear the worker's active plan too.
        let remaining: Vec<_> = edited.into_iter().filter(|todo| todo.id == "u1").collect();
        save_todos(boss, &remaining).unwrap();
        assert!(load_todos(fox).unwrap().is_empty());
        assert_eq!(load_todos(boss).unwrap(), remaining);

        match previous_home {
            Some(value) => crate::env::set_var("JCODE_HOME", value),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }

    #[test]
    fn worker_replacement_save_persists_assigned_lane_and_phase_on_both_sides() {
        let _guard = crate::storage::lock_test_env();
        let previous_home = jcode_env::var_os("JCODE_HOME");
        let dir = tempfile::tempdir().unwrap();
        crate::env::set_var("JCODE_HOME", dir.path());

        let root = "session_canonical_root";
        let worker = "session_canonical_worker";
        let assigned = laned("assigned", 2, "automatic assignment reports");
        let unrelated = laned("unrelated", 3, "other lane");
        save_todos(root, &[assigned.clone(), unrelated.clone()]).unwrap();
        link_worker_lane(root, worker, &stages::lane_id(&assigned)).unwrap();

        // A worker-authored full phases replacement changes ids, lane and phase.
        let mut replacement = vec![
            laned("replacement", 9, "server output reports"),
            laned("added", 10, "another worker lane"),
        ];
        replacement[0].content = "updated worker task".into();
        replacement[0].status = "completed".into();
        replacement[0].details = Some("keep worker details".into());
        replacement[0].waiting_on = vec!["worker-local-task".into()];
        replacement[1].status = "in_progress".into();
        save_todos(worker, &replacement).unwrap();

        let worker_saved = load_todos(worker).unwrap();
        let root_saved = load_todos(root).unwrap();
        let expected_worker: Vec<TodoItem> = replacement
            .iter()
            .map(|todo| TodoItem {
                group: assigned.group.clone(),
                stage: assigned.stage,
                ..todo.clone()
            })
            .collect();
        assert_eq!(worker_saved, expected_worker);
        assert_eq!(root_saved.len(), 3);
        assert_eq!(root_saved[2], unrelated);
        for (root_todo, worker_todo) in root_saved[..2].iter().zip(&worker_saved) {
            assert_eq!(root_todo.group, worker_todo.group);
            assert_eq!(root_todo.stage, Some(2));
            assert_eq!(root_todo.content, worker_todo.content);
            assert_eq!(root_todo.status, worker_todo.status);
            assert_eq!(root_todo.details, worker_todo.details);
            assert_eq!(root_todo.assigned_to.as_deref(), Some(worker));
            assert!(root_todo.waiting_on.is_empty());
        }
        assert_eq!(
            jcode_todo_policy::store::load_snapshot(dir.path(), worker).todos,
            worker_saved
        );
        assert_eq!(
            jcode_todo_policy::store::load_snapshot(dir.path(), root).todos,
            root_saved
        );

        save_todos("session_unlinked", &replacement).unwrap();
        assert_eq!(load_todos("session_unlinked").unwrap(), replacement);
        assert_eq!(load_todos(root).unwrap(), root_saved);
        match previous_home {
            Some(value) => crate::env::set_var("JCODE_HOME", value),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }
}
