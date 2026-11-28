//! Durable coordinator state. A Worker can only produce a proposal; only the
//! Lead can review it, apply it against its original baseline, and verify it.
mod proposal;
mod quota;
mod routing;
mod scheduling;
mod verification;
mod worker;
#[cfg(test)]
mod tests;

use crate::config::{WorkDirect, WorkModeConfig};
use crate::protocol::ServerEvent;
use crate::tool::{Tool, ToolContext, ToolOutput};
use anyhow::{Context, Result, bail, ensure};
use jcode_provider_core::{ModelRoute, Provider};
use proposal::Snapshot;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use tokio::sync::{Notify, mpsc};

const MAX_TASKS: usize = 24;
const MAX_GATES: usize = 12;
const MAX_REVIEW_WAIT: u64 = 30;
const LEAD_INSTRUCTIONS: &str = "Active Jcode Multi-Agent Lead. You own implementation, review, integration, and verification. Simple tasks: do them directly; do not initialize a worker plan just to route. Keep critical/full-context work yourself; delegate only worthwhile independent bounded proposals while implementing other files with normal tools. Use work_mode status, plan, delegate, inspect, review, integrate, retry, cancel, wait, and finish. Plan project gates as exact bash commands before doing substantive work; run them in the project after final changes, then call finish. Review actual diff with inspect before review, then integrate; Worker claims are not verification. Do not use legacy swarm or worker-owned todo lanes. Do not send secrets, personal data, or irrelevant code. Reuse verified LibraryCU evidence only under the project AGENTS.md policy. If an actual blocker makes completion impossible, call finish with decision needs_changes and a concrete note. This records blocked work, not success. Do not claim completion.";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contract {
    id: String,
    objective: String,
    context: String,
    role: String,
    complexity: u8,
    #[serde(default)] writable: Vec<String>,
    #[serde(default)] readable: Vec<String>,
    #[serde(default)] forbidden: Vec<String>,
    #[serde(default)] dependencies: Vec<String>,
    constraints: String,
    deliverables: String,
    acceptance: String,
    verification: String,
    #[serde(default)] budget_tokens: Option<u64>,
    #[serde(default)] librarycu_evidence: Vec<String>,
    #[serde(default)] split_from: Option<String>,
}

impl Contract {
    fn validate(&self) -> Result<()> {
        ensure!(valid_id(&self.id), "Task id must be 1-64 ASCII letters, digits, '-' or '_'");
        ensure!((1..=4).contains(&self.complexity), "Complexity must be 1 (routine) to 4 (critical)");
        for (name, value) in [("objective", &self.objective), ("role", &self.role), ("constraints", &self.constraints), ("deliverables", &self.deliverables), ("acceptance", &self.acceptance), ("verification", &self.verification)] {
            ensure!(!value.trim().is_empty() && value.len() <= 2_000, "Contract {name} must be focused and nonempty");
        }
        ensure!(self.context.len() <= 8_000 && self.dependencies.len() <= MAX_TASKS, "Worker contract is too large");
        ensure!(self.librarycu_evidence.len() <= 8 && self.librarycu_evidence.iter().all(|item| item.len() <= 1_000), "Too many or oversized LibraryCU evidence items");
        ensure!(!self.dependencies.contains(&self.id), "A task cannot depend on itself");
        ensure!(self.budget_tokens != Some(0), "Worker token budget must be positive");
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TaskStatus { Pending, Ready, Running, AwaitingReview, Approved, NeedsChanges, Failed, HandedToLead, Completed, Cancelled }

impl TaskStatus {
    fn terminal(self) -> bool { matches!(self, Self::Completed | Self::Cancelled | Self::HandedToLead) }
    fn owns_files(self) -> bool { matches!(self, Self::Pending | Self::Ready | Self::Running | Self::AwaitingReview | Self::Approved) }
}

#[derive(Serialize, Deserialize)]
struct Task {
    contract: Contract,
    route: String,
    status: TaskStatus,
    attempts: usize,
    snapshot: Option<Snapshot>,
    report: Option<worker::Report>,
    note: Option<String>,
    inspected: bool,
    #[serde(default)]
    inspected_in_message: Option<String>,
    usage: worker::Usage,
    reserved: u64,
    #[serde(default)]
    in_flight: bool,
    #[serde(default)]
    tried_routes: Vec<String>,
    #[serde(default)]
    last_attempt_route: Option<String>,
    #[serde(default)]
    limit_hops: usize,
    #[serde(default)]
    retry_count: usize,
    #[serde(default)]
    handoff_count: usize,
    #[serde(default)]
    reassigned_from: Option<String>,
    #[serde(default)]
    recovery_strategy: Option<String>,
    #[serde(default)]
    handoff: Option<worker::HandoffContext>,
    estimated_cost_micros: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct Gate {
    command: String,
    exit: Option<i32>,
    call: Option<String>,
    #[serde(skip)]
    foreground: bool,
    #[serde(default)]
    stale: bool,
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    workspace: Option<String>,
}

impl Gate {
    fn status(&self) -> &'static str {
        match (self.foreground || self.background.is_some(), self.exit, self.call.is_some()) {
            (true, _, _) => "running",
            (false, Some(0), _) => "passed",
            (false, Some(_), _) => "failed",
            (false, None, true) => "missing_exit_code",
            _ => "unverified",
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct State {
    tasks: BTreeMap<String, Task>,
    gates: BTreeMap<String, Gate>,
    lead_tasks: Vec<String>,
    activity: String,
    changed: bool,
    finished: bool,
    attempts: usize,
    escalations: usize,
    charged_tokens: u64,
    lead_route: String,
    lead_usage: Option<(u64, u64)>,
    incomplete: Option<String>,
    #[serde(default)]
    blocked: bool,
    #[serde(default)]
    workspace_dir: Option<PathBuf>,
    #[serde(default)]
    limited_routes: BTreeMap<String, String>,
    #[serde(default)]
    handoffs: Vec<String>,
    #[serde(default)]
    model_health: BTreeMap<String, quota::ModelHealth>,
    #[serde(default)]
    shared_quotas: BTreeMap<String, quota::SharedQuotaState>,
    #[serde(default)]
    handoff_count: usize,
    #[serde(default)]
    retry_count: usize,
    #[serde(default)]
    lead_takeovers: Vec<String>,
    #[serde(default)]
    fallback_events: Vec<String>,
    #[serde(default)]
    total_handoff_overhead_tokens: u64,
    #[serde(default)]
    total_handoff_overhead_ms: u64,
}

impl State {
    fn invalidate_gates(&mut self) {
        self.changed = true;
        self.finished = false;
        for gate in self.gates.values_mut() {
            gate.exit = None;
            if gate.foreground || gate.background.is_some() {
                gate.stale = true;
            } else {
                gate.call = None;
            }
            gate.workspace = None;
        }
    }

    fn verification_problem(&self) -> Option<String> {
        let open_tasks = self.tasks.values()
            .filter(|task| task.in_flight || !task.status.terminal())
            .map(|task| task.contract.id.as_str())
            .collect::<Vec<_>>();
        if !open_tasks.is_empty() {
            Some(format!("Worker tasks still need review, integration, recovery, or cancellation: {}", open_tasks.join(", ")))
        } else if !self.handoffs.is_empty() && !self.changed && self.gates.is_empty() {
            Some("Handed-off Worker task(s) require Lead implementation and mandatory quality gates".into())
        } else if (self.changed || !self.tasks.is_empty()) && self.gates.is_empty() {
            Some("No mandatory quality gates have been declared; use work_mode plan".into())
        } else {
            let open_gates = self.gates.iter().filter(|(_, gate)| gate.status() != "passed")
                .map(|(id, gate)| format!("{id}: {}", gate_detail(gate.status(), gate.exit.map(i64::from), gate.background.as_deref())))
                .collect::<Vec<_>>();
            (!open_gates.is_empty()).then(|| format!("Mandatory quality gates not passed: {}. See work_mode status for exact commands", open_gates.join(", ")))
        }
    }

    fn finish(&mut self) -> Result<()> {
        if let Some(reason) = self.verification_problem() { bail!("{reason}"); }
        self.finished = true;
        self.blocked = false;
        self.handoffs.clear();
        self.incomplete = None;
        self.activity = "verified".into();
        Ok(())
    }

    fn block(&mut self, note: &str) -> Result<()> {
        ensure!(!self.finished, "This run is already verified");
        ensure!(!self.tasks.values().any(|task| task.in_flight), "Wait for or cancel active Workers before marking the run blocked");
        ensure!(!self.gates.values().any(|gate| gate.status() == "running"), "Wait for or cancel active quality gates before marking the run blocked");
        self.blocked = true;
        self.incomplete = Some(note.into());
        self.activity = "blocked".into();
        Ok(())
    }

    fn status(&self) -> Value {
        let now = quota::now_unix_secs();
        json!({
            "lead": self.lead_route, "activity": self.activity, "lead_tasks": self.lead_tasks,
            "lead_usage_this_run": self.lead_usage.map(|(input, output)| json!({"input": input, "output": output})),
            "incomplete": self.incomplete, "finished": self.finished, "blocked": self.blocked, "worker_attempts": self.attempts,
            "escalations": self.escalations, "retry_count": self.retry_count, "handoff_count": self.handoff_count,
            "routing_basis": "heuristic; prices/quota only when known",
            "limited_routes": self.limited_routes,
            "handed_to_lead": self.handoffs,
            "lead_takeovers": self.lead_takeovers,
            "fallback_events": self.fallback_events,
            "handoff_overhead": {"tokens": self.total_handoff_overhead_tokens, "ms": self.total_handoff_overhead_ms},
            "shared_quotas": self.shared_quotas.values().map(|sq| json!({
                "group": sq.group, "status": sq.status, "exhausted": sq.exhausted,
                "cooldown_remaining_secs": sq.cooldown_until_unix_secs.map(|u| u.saturating_sub(now)),
                "limit_kind": sq.last_limit_kind, "reason": sq.reason,
            })).collect::<Vec<_>>(),
            "model_availability": self.model_health.values().map(|mh| json!({
                "route": mh.route, "shared_group": mh.shared_group, "available": mh.available,
                "quota_status": mh.quota_status,
                "cooldown_remaining_secs": mh.cooldown_until_unix_secs.map(|u| u.saturating_sub(now)),
                "limit_kind": mh.last_limit_kind, "failures": mh.failure_count, "successes": mh.success_count,
                "avg_latency_ms": mh.avg_latency_ms(), "observed_context_window": mh.observed_context_window,
            })).collect::<Vec<_>>(),
            "tasks": self.tasks.values().map(|task| json!({"id":task.contract.id, "objective":task.contract.objective,
                "role":task.contract.role, "complexity": task.contract.complexity, "route":task.route,
                "last_attempt_route": task.last_attempt_route,
                "reassigned_from": task.reassigned_from, "recovery_strategy": task.recovery_strategy,
                "state":task.status, "dependencies":task.contract.dependencies, "attempts": task.attempts,
                "retry_count": task.retry_count, "handoff_count": task.handoff_count,
                "tried_routes": task.tried_routes,
                "preserved_progress": task.handoff.as_ref().map(|h| json!({
                    "modified_files": h.modified_files, "partial_edits": h.partial_edits.len(),
                    "remaining_work": h.remaining_work, "unresolved_errors": h.unresolved_errors,
                })),
                "provider_reported_usage_last_attempt":task.usage,
                "estimated_cost_last_attempt_micros":task.estimated_cost_micros, "note":task.note})).collect::<Vec<_>>(),
            "quality_gates": self.gates.iter().map(|(id, gate)| json!({"id": id, "command": gate.command, "status": gate.status(),
                "exit_code": gate.exit, "tool_call": gate.call, "background": gate.background})).collect::<Vec<_>>(),
        })
    }
}

struct Run {
    path: PathBuf,
    state: Mutex<State>,
    changed: Notify,
    jobs: Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>,
}

impl Run {
    fn lock(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }
    fn save(&self, state: &State) -> Result<()> {
        crate::storage::write_json_secret(&self.path, state)?;
        self.changed.notify_waiters();
        Ok(())
    }
}

fn state_path(session: &str) -> Result<PathBuf> {
    ensure!(!session.is_empty() && session.len() < 192 && session.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')), "Invalid session id for Work Mode");
    Ok(crate::storage::jcode_dir()?.join("work-mode").join(format!("{session}.json")))
}

fn load_run(session: &str) -> Result<Arc<Run>> {
    type Runs = Mutex<HashMap<PathBuf, Weak<Run>>>;
    static RUNS: OnceLock<Runs> = OnceLock::new();
    let path = state_path(session)?;
    let mut cache = RUNS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(run) = cache.get(&path).and_then(Weak::upgrade) { return Ok(run); }
    let mut state: State = match std::fs::File::open(&path) {
        Ok(file) => serde_json::from_reader(file).context("Could not reopen saved Work Mode state")?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => State::default(),
        Err(error) => return Err(error.into()),
    };
    // In-flight requests cannot be replayed automatically after a daemon crash.
    for task in state.tasks.values_mut() {
        if task.in_flight || task.status == TaskStatus::Running {
            if task.status != TaskStatus::Cancelled {
                task.status = TaskStatus::Failed;
                task.note = Some("Daemon restarted during the request; retry explicitly or complete directly".into());
            }
            state.charged_tokens = state.charged_tokens.saturating_add(task.reserved);
            task.reserved = 0;
            task.in_flight = false;
        }
    }
    cache.retain(|_, run| run.strong_count() > 0);
    let run = Arc::new(Run { path: path.clone(), state: Mutex::new(state), changed: Notify::new(), jobs: Mutex::new(HashMap::new()) });
    cache.insert(path, Arc::downgrade(&run));
    Ok(run)
}

pub(crate) async fn archive_run(session: &str) -> Result<(Value, String)> {
    ensure!(active(session).is_none(), "Wait for the current Multi-Agent turn to end first");
    let run = load_run(session)?;
    let cwd = run.lock().workspace_dir.clone();
    run.refresh_gates(session, cwd.as_deref()).await?;
    let backgrounds = run.lock().gates.values().filter_map(|gate| gate.background.clone()).collect::<Vec<_>>();
    for id in backgrounds {
        let manager = crate::background::global();
        ensure!(!manager.is_live_task(&id) && !manager.status(&id).await.is_some_and(|task| {
            task.session_id == session && task.status == crate::bus::BackgroundTaskStatus::Running
        }), "Quality gate background task {id} is still running; wait for it first");
    }
    let mut state = run.lock();
    if state.lead_route.is_empty() {
        return Ok((json!({"archived": false}), "No Multi-Agent run to archive. Your next prompt can start one.".into()));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let archive = run.path.with_file_name(format!("{session}.archived-{id}.json"));
    crate::storage::write_json_secret(&archive, &*state)?;
    let empty = State::default();
    run.save(&empty)?;
    *state = empty;
    Ok((json!({"archived": true, "archive_id": id}), format!("Previous Multi-Agent run archived ({id}). Its result was not changed. Send a new prompt to start a fresh plan.")))
}

fn gate_detail(status: &str, exit: Option<i64>, background: Option<&str>) -> String {
    match status {
        "passed" => "passed".into(),
        "failed" => exit.map_or_else(|| "failed".into(), |code| format!("failed (exit {code})")),
        "running" => background.map_or_else(|| "running".into(), |id| format!("running (background task {id})")),
        "missing_exit_code" => "no exit code; rerun the exact command".into(),
        _ => "unverified; run the exact command".into(),
    }
}

pub(crate) async fn runtime_command(session: &str, provider: &dyn Provider, args: &[String]) -> Result<(Value, String)> {
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let selectors = if matches!(args.as_slice(), ["routes", ..] | ["set", "lead" | "worker-pool" | "worker_pool" | "fallback-leads" | "fallback_leads", ..]) {
        crate::config::Config::work_mode_catalog_selectors(&provider.model_routes())
    } else { Vec::new() };
    let mut message = crate::config::Config::work_mode_command(&args, &selectors)?;
    let mut data = json!({"settings": crate::config::config().agents.work_mode});
    if matches!(args.as_slice(), [] | ["status"] | ["show"]) {
        let current = active(session);
        let run = load_run(session)?;
        let cwd = run.lock().workspace_dir.clone();
        run.refresh_gates(session, cwd.as_deref()).await?;
        let status = run.lock().status();
        append_execution_status(&mut message, &status, current.is_some());
        data["execution"] = status;
    }
    Ok((data, message))
}

fn append_execution_status(message: &mut String, status: &Value, active: bool) {
    let when = if active { "Active" } else { "Last" };
    if let Some(lead) = status["lead"].as_str().filter(|lead| !lead.is_empty()) {
            message.push_str(&format!(
                "\n{when} Lead: {lead} · {} · retries {} · handoffs {}",
                status["activity"].as_str().unwrap_or("unknown"),
                status["retry_count"].as_u64().unwrap_or(0),
                status["handoff_count"].as_u64().unwrap_or(0),
            ));
            if let Some(takeovers) = status["lead_takeovers"].as_array().filter(|t| !t.is_empty()) {
                for event in takeovers {
                    if let Some(text) = event.as_str() {
                        message.push_str(&format!("\n  Lead takeover: {text}"));
                    }
                }
            }
            if let Some(quotas) = status["shared_quotas"].as_array().filter(|q| !q.is_empty()) {
                for sq in quotas {
                    let group = sq["group"].as_str().unwrap_or_default();
                    let st = sq["status"].as_str().unwrap_or("unknown");
                    message.push_str(&format!("\n  Shared quota {group}: {st}"));
                }
            }
            if let Some(models) = status["model_availability"].as_array().filter(|m| !m.is_empty()) {
                for mh in models {
                    let route = mh["route"].as_str().unwrap_or_default();
                    let qst = mh["quota_status"].as_str().unwrap_or("unknown");
                    let avail = if mh["available"].as_bool().unwrap_or(true) { "available" } else { "unavailable" };
                    message.push_str(&format!("\n  Model {route}: {avail} ({qst})"));
                }
            }
            if let Some(tasks) = status["tasks"].as_array() {
                if tasks.is_empty() {
                    message.push_str("\n  No Workers were assigned in this run.");
                }
                for task in tasks {
                    let route = task["route"].as_str().unwrap_or("unknown");
                    let attempt = task["last_attempt_route"].as_str().map_or_else(
                        || if task["attempts"].as_u64() == Some(0) { "not started" } else { "not recorded" },
                        |route| route,
                    );
                    message.push_str(&format!("\n  Worker {} · {} · {} · selected {route} · last attempt {attempt}", task["id"].as_str().unwrap_or_default(),
                        task["state"].as_str().unwrap_or_default(), task["role"].as_str().unwrap_or_default()));
                }
            }
            if let Some(gates) = status["quality_gates"].as_array() {
                for gate in gates {
                    let result = gate_detail(gate["status"].as_str().unwrap_or_default(), gate["exit_code"].as_i64(), gate["background"].as_str());
                    message.push_str(&format!("\n  Gate {}: {result}\n    {}", gate["id"].as_str().unwrap_or_default(), gate["command"].as_str().unwrap_or_default()));
                }
            }
            if let Some(reason) = status["incomplete"].as_str() {
                let label = if status["blocked"] == true { "Blocked (not verified)" } else { "Incomplete" };
                message.push_str(&format!("\n{label}: {reason}"));
                if !active {
                    message.push_str("\nResume with a prompt, or use /work-mode new confirm to archive this plan before unrelated work.");
                }
            }
    } else {
        message.push_str("\nNo Multi-Agent run recorded for this session yet.");
    }
}

pub(crate) fn requests_worker_lane(input: &Value) -> bool {
    match input {
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            (matches!(key.as_str(), "owner" | "lane_owner") && value == "worker") || requests_worker_lane(value)
        }),
        Value::Array(items) => items.iter().any(requests_worker_lane),
        _ => false,
    }
}

pub(crate) struct Turn {
    session: String,
    run: Arc<Run>,
    config: WorkModeConfig,
    template: Arc<dyn Provider>,
    routes: Vec<ModelRoute>,
    lead: ModelRoute,
    cwd: Option<PathBuf>,
    events: mpsc::UnboundedSender<ServerEvent>,
}

fn turns() -> &'static Mutex<HashMap<String, Weak<Turn>>> {
    static ACTIVE: OnceLock<Mutex<HashMap<String, Weak<Turn>>>> = OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}

pub(crate) fn active(session: &str) -> Option<Arc<Turn>> {
    turns().lock().unwrap_or_else(|e| e.into_inner()).get(session).and_then(Weak::upgrade)
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut active = turns().lock().unwrap_or_else(|e| e.into_inner());
        if active.get(&self.session).is_some_and(|value| std::ptr::eq(value.as_ptr(), self)) { active.remove(&self.session); }
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(crate) fn is_limit_error_message(error: &str) -> bool {
    quota::classify_error(error).is_some()
}

pub(crate) fn is_completion_error(error: &str) -> bool {
    error.starts_with("Multi-Agent blocked: ") || error.starts_with("Multi-Agent incomplete: ")
}

pub(crate) fn lead_instructions() -> &'static str { LEAD_INSTRUCTIONS }

impl Turn {
    pub(crate) fn begin(session: &str, config: WorkModeConfig, template: Arc<dyn Provider>, selected_method: Option<&str>, cwd: Option<&Path>, events: mpsc::UnboundedSender<ServerEvent>) -> Result<(Arc<Self>, Arc<dyn Provider>)> {
        let routes = template.model_routes();
        let lead = match config.lead.as_deref() {
            Some(spec) => routing::resolve(&routes, spec, config.billing)?,
            None => {
                let route = crate::model_usage::serving_route(template.as_ref(), selected_method)
                    .ok_or_else(|| anyhow::anyhow!("Current Model has no exact catalog route; pick a compatible Lead in /work-mode routes"))?;
                routing::check(&route, config.billing)?;
                route
            }
        };
        let provider = routing::isolated_route(template.as_ref(), &lead, session)?;
        if config.lead.is_none() && let Some(effort) = template.reasoning_effort()
            && provider.available_efforts().contains(&effort.as_str()) {
            provider.set_reasoning_effort(&effort)?;
        }
        let run = load_run(session)?;
        {
            let mut state = run.lock();
            if state.finished { *state = State::default(); }
            state.blocked = false;
            state.activity = "planning".into();
            state.lead_route = routing::selector(&lead);
            state.workspace_dir = cwd.map(Path::to_path_buf);
            run.save(&state)?;
        }
        let turn = Arc::new(Self { session: session.into(), run, config, template, routes, lead, cwd: cwd.map(Path::to_path_buf), events });
        turns().lock().unwrap_or_else(|e| e.into_inner()).insert(session.into(), Arc::downgrade(&turn));
        turn.publish();
        Ok((turn, provider))
    }

    pub(crate) fn active_lead_route(&self) -> String {
        self.run.lock().lead_route.clone()
    }

    pub(crate) fn fallback(&self) -> Option<(String, Arc<dyn Provider>)> {
        let state = self.run.lock();
        let current = state.lead_route.clone();
        routing::select_fallback_lead(&self.config, &self.routes, &current, &state, self.template.as_ref(), &self.session)
            .map(|(route, provider)| (routing::selector(&route), provider))
    }

    pub(crate) fn record_lead_limit(&self, error: &str) -> bool {
        let now = quota::now_unix_secs();
        let mut state = self.run.lock();
        let active_sel = state.lead_route.clone();
        let active_route = routing::resolve(&self.routes, &active_sel, self.config.billing)
            .unwrap_or_else(|_| self.lead.clone());
        let recorded = quota::record_limit(&mut state, &active_route, error, now).is_some();
        if let Err(err) = self.run.save(&state) {
            crate::logging::warn(&format!("Work Mode Lead limit save: {err:#}"));
        }
        drop(state);
        self.publish();
        recorded
    }

    pub(crate) async fn suspend_or_drain_for_lead_failover(&self) -> Result<()> {
        // Give active independent Workers a brief window to finish and preserve proposals.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let has_running = self.run.lock().tasks.values().any(|task| task.in_flight);
            if !has_running || tokio::time::Instant::now() >= deadline {
                break;
            }
            let notify = self.run.changed.notified();
            tokio::pin!(notify);
            notify.as_mut().enable();
            let _ = tokio::time::timeout_at(deadline, notify).await;
        }
        let mut state = self.run.lock();
        let mut suspended = Vec::new();
        for (id, task) in state.tasks.iter_mut() {
            if task.in_flight {
                if let Some(cancel) = self.run.jobs.lock().unwrap_or_else(|e| e.into_inner()).remove(id) {
                    let _ = cancel.send(());
                }
                task.in_flight = false;
                task.reserved = 0;
                task.status = TaskStatus::Pending;
                task.note = Some("Paused during Lead failover; ready for replacement Lead".into());
                suspended.push(id.clone());
            }
        }
        if !suspended.is_empty() {
            state.fallback_events.push(format!("Paused running Worker(s) [{}] for Lead failover", suspended.join(", ")));
        }
        self.run.save(&state)?;
        drop(state);
        self.publish();
        Ok(())
    }

    pub(crate) fn failover_handoff_summary(&self, new_lead: &str, previous_lead: &str) -> String {
        let state = self.run.lock();
        let pending_review = state.tasks.values()
            .filter(|t| t.status == TaskStatus::AwaitingReview)
            .map(|t| t.contract.id.as_str())
            .collect::<Vec<_>>();
        let pending_handoffs = state.handoffs.join(", ");
        let open_gates = state.gates.iter()
            .filter(|(_, g)| g.exit != Some(0))
            .map(|(id, g)| format!("{id}: {}", g.command))
            .collect::<Vec<_>>();
        format!(
            "Lead quota failover: switched from {previous_lead} to {new_lead}. Preserve prior planning decisions and complete remaining work: \
            reviewable proposals=[{}], handed-off tasks=[{}], pending quality gates=[{}], lead_tasks=[{}]. \
            You must inspect/review/integrate any proposals, finish incomplete work, pass all mandatory gates, and call work_mode finish.",
            pending_review.join(", "),
            pending_handoffs,
            open_gates.join("; "),
            state.lead_tasks.join("; ")
        )
    }

    pub(crate) fn note_fallback(&self, selector: String) -> Result<()> {
        let mut state = self.run.lock();
        let previous = state.lead_route.clone();
        state.escalations += 1;
        state.handoff_count += 1;
        state.lead_route = selector.clone();
        state.activity = "authorized Lead fallback".into();
        let event = format!("{previous} -> {selector}");
        state.lead_takeovers.push(event.clone());
        state.fallback_events.push(format!("Lead takeover: {event}"));
        self.run.save(&state)?;
        drop(state);
        self.publish();
        Ok(())
    }

    pub(crate) fn failure(&self, reason: &str) {
        let mut state = self.run.lock();
        state.blocked = false;
        state.incomplete = Some(reason.chars().take(600).collect());
        state.finished = false;
        state.activity = "incomplete".into();
        if let Err(error) = self.run.save(&state) { crate::logging::warn(&format!("Work Mode state save: {error:#}")); }
        drop(state);
        self.publish();
    }

    pub(crate) async fn completion_problem(&self) -> Result<Option<String>> {
        self.refresh_gates().await?;
        let state = self.run.lock();
        if state.finished || state.blocked { return Ok(None); }
        if !state.handoffs.is_empty() {
            return Ok(Some(format!(
                "Worker task(s) [{}] hit provider limits and were handed to the Lead. Implement them directly, pass all quality gates, and call work_mode finish",
                state.handoffs.join(", ")
            )));
        }
        Ok(state.verification_problem().or_else(|| {
            (state.changed || !state.tasks.is_empty() || !state.gates.is_empty()).then(|| "Run work_mode finish after reviewing combined changes and verifying the original request".into())
        }))
    }

    pub(crate) fn blocked_reason(&self) -> Option<String> {
        let state = self.run.lock();
        if state.blocked { state.incomplete.clone() } else { None }
    }

    pub(crate) fn finish_turn(&self) -> Result<()> {
        let mut state = self.run.lock();
        state.finish()?;
        self.run.save(&state)?;
        drop(state);
        self.publish();
        Ok(())
    }

    pub(crate) fn record_lead_usage(&self, input: Option<u64>, output: Option<u64>) {
        if input.is_none() && output.is_none() { return; }
        let mut state = self.run.lock();
        let (old_input, old_output) = state.lead_usage.unwrap_or_default();
        state.lead_usage = Some((old_input.saturating_add(input.unwrap_or(0)), old_output.saturating_add(output.unwrap_or(0))));
    }

    fn publish(&self) {
        let state = self.run.lock();
        let now = quota::now_unix_secs();
        let running = state.tasks.values().filter(|task| task.status == TaskStatus::Running).count();
        let review = state.tasks.values().filter(|task| task.status == TaskStatus::AwaitingReview).count();
        let handoffs = state.handoffs.len();
        let cooldowns = state.model_health.values().filter(|h| !h.available && h.cooldown_until_unix_secs.is_some_and(|u| u > now)).count();
        let mut phase = format!("Lead {} · {} · {running} running · {review} review", state.activity, state.lead_route);
        if handoffs > 0 { phase.push_str(&format!(" · {handoffs} handoff")); }
        if cooldowns > 0 { phase.push_str(&format!(" · {cooldowns} cooldown")); }
        let _ = self.events.send(ServerEvent::ConnectionPhase { phase });
    }
}

#[derive(Default)]
pub(crate) struct WorkModeTool;

#[async_trait::async_trait]
impl Tool for WorkModeTool {
    fn name(&self) -> &str { "work_mode" }
    fn description(&self) -> &str { "Multi-Agent Lead: plan gates, delegate, review, integrate, finish." }
    fn parameters_schema(&self) -> Value {
        json!({"type":"object", "properties":{
            "action":{"type":"string","enum":["status","plan","delegate","wait","inspect","review","integrate","retry","cancel","finish","activity"]},
            "id":{"type":"string"},"route":{"type":"string","description":"Exact authorized model route"},
            "decision":{"type":"string","enum":["approve","needs_changes"]},"note":{"type":"string"},
            "activity":{"type":"string","enum":["planning","coding","reviewing","integrating","verifying"]},
            "lead_tasks":{"type":"array","items":{"type":"string"}},
            "gates":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"command":{"type":"string"}},"required":["id","command"]}},
            "contract":{"type":"object","properties":{
                "id":{"type":"string"},"objective":{"type":"string"},"context":{"type":"string"},"role":{"type":"string"},"complexity":{"type":"integer"},
                "writable":{"type":"array","items":{"type":"string"}},"readable":{"type":"array","items":{"type":"string"}},"forbidden":{"type":"array","items":{"type":"string"}},
                "dependencies":{"type":"array","items":{"type":"string"}},"constraints":{"type":"string"},"deliverables":{"type":"string"},"acceptance":{"type":"string"},"verification":{"type":"string"},"budget_tokens":{"type":"integer"},"librarycu_evidence":{"type":"array","items":{"type":"string"}},"split_from":{"type":"string"}
            },"required":["id","objective","context","role","complexity","constraints","deliverables","acceptance","verification"]}
        },"required":["action"]})
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let turn = active(&ctx.session_id).context("work_mode is available only on the active Multi-Agent Lead turn")?;
        let output = turn.execute(input, &ctx.message_id).await?;
        Ok(ToolOutput::new(output).with_title("Multi-Agent Lead"))
    }
}

#[derive(Deserialize)]
struct GateInput { id: String, command: String }

fn text<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    input[key].as_str().filter(|text| !text.trim().is_empty()).with_context(|| format!("Missing '{key}'"))
}

fn task_mut<'a>(state: &'a mut State, input: &Value) -> Result<&'a mut Task> {
    let id = text(input, "id")?;
    state.tasks.get_mut(id).with_context(|| format!("Unknown Worker task '{id}'"))
}

fn bounded_note(input: &Value) -> Result<&str> {
    let note = text(input, "note")?;
    ensure!(note.len() <= 4_000, "Review or recovery note is too large");
    Ok(note)
}

impl Turn {
    async fn execute(self: &Arc<Self>, input: Value, message: &str) -> Result<String> {
        let action = text(&input, "action")?;
        if matches!(action, "status" | "finish") { self.refresh_gates().await?; }
        if action == "wait" {
            let notify = self.run.changed.notified();
            tokio::pin!(notify);
            notify.as_mut().enable();
            if self.run.lock().tasks.values().any(|task| task.status == TaskStatus::Running) {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(MAX_REVIEW_WAIT), notify).await;
            }
        }
        let response = {
            let mut state = self.run.lock();
            let response = match action {
                "status" | "wait" => None,
                "activity" => {
                    let activity = text(&input, "activity")?;
                    ensure!(["planning", "coding", "reviewing", "integrating", "verifying"].contains(&activity), "Unknown Lead activity");
                    state.activity = activity.into();
                    None
                }
                "plan" => { Self::plan(&mut state, &input)?; None }
                "delegate" => { self.delegate(&mut state, &input)?; None }
                "inspect" => {
                    let task = task_mut(&mut state, &input)?;
                    ensure!(matches!(task.status, TaskStatus::AwaitingReview | TaskStatus::Approved), "No reviewable proposal");
                    let report = task.report.as_ref().context("Missing Worker report")?;
                    let proposal = task.snapshot.as_ref().context("Missing Worker snapshot")?.propose(&report.edits)?;
                    let report = json!({"summary":report.summary, "modified_files":proposal.modified_files(), "commands":[], "tests":[], "test_results":"not executed; Lead verification required", "risks":report.risks, "unresolved":report.unresolved});
                    state.activity = "reviewing".into();
                    Some(format!("{report:#}\n\n{}", proposal.diff()))
                }
                "review" => {
                    let note = bounded_note(&input)?;
                    let task = task_mut(&mut state, &input)?;
                    ensure!(task.status == TaskStatus::AwaitingReview && task.inspected
                        && task.inspected_in_message.as_deref() != Some(message),
                        "Inspect the actual proposal diff/evidence in a previous model step before recording a review");
                    task.status = match text(&input, "decision")? {
                        "approve" => TaskStatus::Approved,
                        "needs_changes" => TaskStatus::NeedsChanges,
                        _ => bail!("Unknown review decision"),
                    };
                    task.note = Some(note.into());
                    state.activity = "reviewing".into();
                    None
                }
                "integrate" => {
                    let task = task_mut(&mut state, &input)?;
                    ensure!(task.status == TaskStatus::Approved && task.inspected, "Only inspected and approved proposals can be integrated");
                    let proposal = task.snapshot.as_ref().context("Missing Worker snapshot")?.propose(&task.report.as_ref().context("Missing Worker report")?.edits)?;
                    match proposal.apply() {
                        Ok(()) => {
                            task.status = TaskStatus::Completed;
                            let changed = !proposal.modified_files().is_empty();
                            task.snapshot = None;
                            task.report = None;
                            if changed { state.invalidate_gates(); }
                        }
                        Err(error) => {
                            task.status = TaskStatus::NeedsChanges;
                            task.note = Some(format!("Integration refused: {error:#}"));
                        }
                    }
                    state.activity = "integrating".into();
                    None
                }
                "retry" => { self.retry(&mut state, &input)?; None }
                "cancel" => {
                    let note = bounded_note(&input)?;
                    let task = task_mut(&mut state, &input)?;
                    ensure!(!task.status.terminal(), "Task is already terminal");
                    task.status = TaskStatus::Cancelled;
                    task.note = Some(note.into());
                    task.report = None;
                    task.snapshot = None;
                    if let Some(cancel) = self.run.jobs.lock().unwrap_or_else(|e| e.into_inner()).remove(&task.contract.id) {
                        let _ = cancel.send(());
                    }
                    None
                }
                "finish" => {
                    match input["decision"].as_str() {
                        None | Some("approve") => state.finish()?,
                        Some("needs_changes") => state.block(bounded_note(&input)?)?,
                        _ => bail!("Finish decision must be approve or needs_changes"),
                    }
                    None
                }
                _ => bail!("Unknown Work Mode action"),
            };
            if !matches!(action, "status" | "wait") { self.run.save(&state)?; }
            response
        };
        if !matches!(action, "finish" | "status") { self.schedule()?; }
        self.publish();
        Ok(response.unwrap_or_else(|| self.run.lock().status().to_string()))
    }

    fn plan(state: &mut State, input: &Value) -> Result<()> {
        let gates: Vec<GateInput> = serde_json::from_value(input.get("gates").cloned().unwrap_or_else(|| json!([])))?;
        let tasks: Vec<String> = serde_json::from_value(input.get("lead_tasks").cloned().unwrap_or_else(|| json!([])))?;
        ensure!(tasks.len() <= MAX_TASKS && tasks.iter().all(|item| item.len() <= 250), "Too many or oversized Lead tasks");
        ensure!(gates.len() <= MAX_GATES, "Too many mandatory gates");
        let mut seen = BTreeSet::new();
        for gate in &gates {
            ensure!(valid_id(&gate.id) && gate.command.len() <= 1_000 && !gate.command.trim().is_empty(), "Invalid mandatory quality gate");
            ensure!(seen.insert(&gate.id), "Duplicate mandatory quality gate");
            if let Some(existing) = state.gates.get(&gate.id) {
                ensure!(existing.command == gate.command, "A declared mandatory gate cannot be replaced or removed");
            }
        }
        ensure!(state.gates.len() + gates.iter().filter(|gate| !state.gates.contains_key(&gate.id)).count() <= MAX_GATES, "Too many mandatory gates");
        for gate in gates {
            state.gates.entry(gate.id).or_insert(Gate { command: gate.command, exit: None, call: None, foreground: false, stale: false, background: None, workspace: None });
        }
        state.lead_tasks = tasks;
        state.finished = false;
        Ok(())
    }

    fn delegate(&self, state: &mut State, input: &Value) -> Result<()> {
        ensure!(self.config.direct == WorkDirect::Adaptive && self.config.max_workers > 0, "Worker delegation is disabled; implement directly");
        ensure!(!state.gates.is_empty(), "Declare mandatory quality gates before delegation");
        ensure!(state.tasks.len() < MAX_TASKS, "Worker task limit reached; use direct Lead execution");
        let contract: Contract = serde_json::from_value(input["contract"].clone())?;
        contract.validate()?;
        ensure!((2..=3).contains(&contract.complexity), "Keep routine and critical implementation Lead-owned; use a level 2/3 bounded supporting task when justified");
        ensure!(!state.tasks.contains_key(&contract.id), "Task id already exists; use retry");
        for dependency in &contract.dependencies {
            ensure!(state.tasks.contains_key(dependency), "Declare dependency '{dependency}' first");
        }
        self.check_scope(state, &contract)?;
        let route = routing::worker_route(&self.config, &self.routes, &self.lead, state, input["route"].as_str(), None, contract.complexity)?;
        let id = contract.id.clone();
        state.tasks.insert(id, Task { contract, route: routing::selector(&route), status: TaskStatus::Pending, attempts: 0, snapshot: None, report: None, note: None, inspected: false, inspected_in_message: None, usage: Default::default(), reserved: 0, in_flight: false, tried_routes: Vec::new(), last_attempt_route: None, limit_hops: 0, retry_count: 0, handoff_count: 0, reassigned_from: None, recovery_strategy: None, handoff: None, estimated_cost_micros: None });
        state.finished = false;
        Ok(())
    }

    fn check_scope(&self, state: &State, contract: &Contract) -> Result<()> {
        let cwd = self.cwd.as_deref().context("Workers require a project working directory")?;
        // Validate normalized paths and immutable-snapshot eligibility before
        // admitting the task. Capture fresh contents only after dependencies.
        Snapshot::capture(cwd, &contract.writable, &contract.readable, &contract.forbidden)?;
        for other in state.tasks.values().filter(|task| task.contract.id != contract.id && task.status.owns_files()) {
            if contract.dependencies.contains(&other.contract.id) { continue; }
            ensure!(!contract.writable.iter().any(|path| other.contract.writable.contains(path)), "Writable scope overlaps Worker task '{}'", other.contract.id);
        }
        Ok(())
    }

    fn retry(&self, state: &mut State, input: &Value) -> Result<()> {
        ensure!(self.config.direct == WorkDirect::Adaptive, "Worker delegation is disabled");
        let note = bounded_note(input)?;
        let id = text(input, "id")?;
        let task = state.tasks.get(id).context("Unknown Worker task")?;
        ensure!(matches!(task.status, TaskStatus::Failed | TaskStatus::NeedsChanges), "Only failed or rejected proposals can be retried");
        ensure!(task.attempts <= self.config.retries, "Worker retries exhausted; keep useful evidence and complete directly");
        self.check_scope(state, &task.contract)?;
        let route = routing::worker_route(&self.config, &self.routes, &self.lead, state, input["route"].as_str(), Some(&task.route), task.contract.complexity)?;
        let route = routing::selector(&route);
        let task = state.tasks.get_mut(id).unwrap();
        if route != task.route {
            task.reassigned_from = Some(task.route.clone());
            task.handoff_count += 1;
            state.handoff_count += 1;
            state.escalations += 1;
        }
        task.retry_count += 1;
        state.retry_count += 1;
        task.route = route;
        task.status = TaskStatus::Pending;
        task.note = Some(note.into());
        task.inspected = false;
        task.inspected_in_message = None;
        state.finished = false;
        Ok(())
    }
}

impl Turn {
    pub(crate) fn record_diff_exposed(&self, id: &str, message: &str) -> Result<()> {
        let mut state = self.run.lock();
        if let Some(task) = state.tasks.get_mut(id) && task.status == TaskStatus::AwaitingReview {
            task.inspected = true;
            task.inspected_in_message = Some(message.to_owned());
            self.run.save(&state)?;
        }
        Ok(())
    }
}
