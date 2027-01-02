//! Daemon-owned turn-end continuation for every client. The persisted session
//! policy owns auto-poke and workflow follow-ups, including while disconnected.
//! Clients only control and display this state.
use crate::{agent::Agent, protocol::ServerEvent, todo};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tokio::sync::mpsc;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Workflow {
    kind: String,
    plan_only: bool,
    focus: Option<String>,
    active: bool,
}

const INTERRUPT_PAUSE_REARM_SECS: u64 = 5 * 60;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct LoopState {
    version: u32,
    poke_enabled: bool,
    rearm_on_user_turn: bool,
    user_prompt_since_pause: bool,
    paused_at_unix_secs: Option<u64>,
    paused_todo_fingerprint: Option<String>,
    workflow: Option<Workflow>,
    policy: todo::followup::FollowUpPolicy,
    turns: u64,
    last_notice: Option<String>,
    /// When the model was last flagged for sync wait. The model-facing window
    /// restarts here so each flag needs a fresh bad stretch. The TUI row does
    /// not reset.
    sync_wait_flagged_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Default for LoopState {
    fn default() -> Self {
        Self {
            version: 1,
            poke_enabled: false,
            rearm_on_user_turn: false,
            user_prompt_since_pause: false,
            paused_at_unix_secs: None,
            paused_todo_fingerprint: None,
            workflow: None,
            policy: todo::followup::FollowUpPolicy::new(false),
            turns: 0,
            last_notice: None,
            sync_wait_flagged_at: None,
        }
    }
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn todo_fingerprint(session_id: &str) -> Option<String> {
    let todos = match todo::load_todos(session_id) {
        Ok(todos) => todos,
        Err(error) => {
            crate::logging::warn(&format!(
                "Cannot load loop todo fingerprint for {session_id}: {error}"
            ));
            return None;
        }
    };
    match serde_json::to_string(&todos) {
        Ok(fingerprint) => Some(fingerprint),
        Err(error) => {
            crate::logging::warn(&format!(
                "Cannot serialize loop todo fingerprint for {session_id}: {error}"
            ));
            None
        }
    }
}

fn rearm_state(state: &mut LoopState) {
    state.rearm_on_user_turn = false;
    state.user_prompt_since_pause = false;
    state.paused_at_unix_secs = None;
    state.paused_todo_fingerprint = None;
    state.poke_enabled = true;
    state.policy = todo::followup::FollowUpPolicy::new(true);
    state.last_notice = None;
}

fn state_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn state_path_at(root: &Path, session_id: &str) -> Result<PathBuf> {
    if session_id.is_empty()
        || !session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        bail!("Invalid runtime session ID");
    }
    Ok(root.join("remote-loops").join(format!("{session_id}.json")))
}

fn state_path(session_id: &str) -> Result<PathBuf> {
    state_path_at(&crate::storage::jcode_dir()?, session_id)
}

fn read_state(path: &Path) -> Result<LoopState> {
    if !path.exists() {
        return Ok(LoopState::default());
    }
    let state: LoopState =
        crate::storage::read_json(path).context("Cannot read persisted remote loop state")?;
    if state.version != 1 {
        bail!("Unsupported remote loop state version {}", state.version);
    }
    Ok(state)
}

/// Initialize daemon continuation once for any session. Never re-arm an explicit
/// /poke off or reset completion gates when another client attaches.
pub(super) fn initialize_remote_session(session_id: &str, enabled: bool) -> Result<()> {
    initialize_loop_state(session_id, todo::FollowUpPolicy::new(enabled))
}

/// Capture the child's independent copy before its first prompt can change
/// it. Forks that take over a conversation and transfers still own their plan.
pub fn initialize_split_session(session_id: &str) -> Result<()> {
    let inherited = snapshot(session_id)?;
    if inherited.todos.is_empty() && inherited.goals.is_empty() {
        return Ok(());
    }
    let enabled = crate::config::config().features.auto_poke;
    initialize_loop_state(
        session_id,
        todo::FollowUpPolicy::for_split(enabled, inherited),
    )
}

fn initialize_loop_state(session_id: &str, policy: todo::FollowUpPolicy) -> Result<()> {
    let _lock = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    let path = state_path(session_id)?;
    if path.exists() {
        return Ok(());
    }
    let state = LoopState {
        poke_enabled: policy.is_enabled(),
        policy,
        ..Default::default()
    };
    crate::storage::write_json(&path, &state)?;
    Ok(())
}

/// Record that the user sent a prompt after an Escape interrupt paused
/// auto-poke, and re-arm if the pause timeout has also elapsed (or todos
/// changed). Never overrides an explicit `/poke off`.
pub(super) fn rearm_on_user_turn(session_id: &str) -> Result<bool> {
    let _lock = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    let path = state_path(session_id)?;
    if !path.exists() {
        return Ok(false);
    }
    let mut state = read_state(&path)?;
    if !state.rearm_on_user_turn {
        return Ok(false);
    }
    state.user_prompt_since_pause = true;
    let current_todo_fp = todo_fingerprint(session_id);
    let rearmed = maybe_rearm_paused_state(
        session_id,
        &mut state,
        now_unix_secs(),
        current_todo_fp.as_deref(),
    )
    .is_some();
    crate::storage::write_json(&path, &state)?;
    Ok(rearmed)
}

fn maybe_rearm_paused_state(
    session_id: &str,
    state: &mut LoopState,
    now_secs: u64,
    current_todo_fp: Option<&str>,
) -> Option<&'static str> {
    if !state.rearm_on_user_turn {
        return None;
    }
    let elapsed_ready = state
        .paused_at_unix_secs
        .is_some_and(|paused_at| now_secs.saturating_sub(paused_at) >= INTERRUPT_PAUSE_REARM_SECS);
    let todos_changed = state.paused_todo_fingerprint.as_deref() != current_todo_fp;
    let reason = if todos_changed {
        "todos_updated_after_interrupt"
    } else if elapsed_ready && state.user_prompt_since_pause {
        "pause_timeout_and_user_turn"
    } else {
        return None;
    };
    rearm_state(state);
    crate::logging::info(&format!(
        "AUTO_POKE_DECISION owner=daemon session={session_id} action=rearm reason={reason}"
    ));
    Some(reason)
}

fn update_state<T>(
    session_id: &str,
    action: impl FnOnce(&mut LoopState) -> Result<T>,
) -> Result<T> {
    let _lock = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    let path = state_path(session_id)?;
    let mut state = read_state(&path)?;
    let value = action(&mut state)?;
    crate::storage::write_json(&path, &state)?;
    Ok(value)
}

pub(super) fn handles(command: &str) -> bool {
    matches!(command, "poke" | "improve" | "refactor" | "fix")
}

fn status_data(session_id: &str, state: &LoopState) -> Result<Value> {
    let todos = todo::load_todos(session_id)?;
    Ok(
        json!({"session_id": session_id, "poke_enabled": state.poke_enabled,
        "workflow": state.workflow, "turns": state.turns, "last_notice": state.last_notice,
        "todos": todos, "server_owned": true}),
    )
}

fn status_result(session_id: &str, state: &LoopState) -> Result<(Value, String)> {
    let data = status_data(session_id, state)?;
    Ok((data.clone(), serde_json::to_string_pretty(&data)?))
}

fn is_poke_restart(args: &[String]) -> bool {
    args.is_empty() || matches!(args, [action] if matches!(action.as_str(), "continue" | "resume"))
}

/// A busy session can arm continuation, but must not dispatch a second turn.
pub(super) fn control_for_turn(
    session_id: &str,
    command: &str,
    args: &[String],
    busy: bool,
) -> Result<Option<(Value, String)>> {
    if busy && command == "poke" && is_poke_restart(args) {
        return control(session_id, command, &["on".into()]);
    }
    control(session_id, command, args)
}

/// Status and stop do not need the Agent mutex. A user can disarm a loop while
/// its current model/tool turn is running. Stopping never cancels unrelated work.
pub(super) fn control(
    session_id: &str,
    command: &str,
    args: &[String],
) -> Result<Option<(Value, String)>> {
    if !matches!(command, "poke" | "improve" | "refactor") {
        return Ok(None);
    }
    let [action] = args else {
        return Ok(None);
    };
    if action == "status" {
        let _lock = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        return status_result(session_id, &read_state(&state_path(session_id)?)?).map(Some);
    }
    if command == "poke" && action == "on" {
        return update_state(session_id, |state| {
            state.rearm_on_user_turn = false;
            state.user_prompt_since_pause = false;
            state.paused_at_unix_secs = None;
            state.paused_todo_fingerprint = None;
            if !state.poke_enabled {
                state.poke_enabled = true;
                state.policy = todo::followup::FollowUpPolicy::new(true);
            }
            if let Some(workflow) = state.workflow.as_mut() {
                workflow.active = true;
            }
            let message =
                "Daemon auto-poke enabled. Continuation will be checked at the next turn boundary."
                    .to_string();
            state.last_notice = Some(message.clone());
            let data = status_data(session_id, state)?;
            Ok(Some((data, message)))
        });
    }
    if command == "poke" && action == "pause" {
        return update_state(session_id, |state| {
            if state.poke_enabled {
                state.rearm_on_user_turn = true;
                state.user_prompt_since_pause = false;
                state.paused_at_unix_secs = Some(now_unix_secs());
                state.paused_todo_fingerprint = todo_fingerprint(session_id);
            }
            state.poke_enabled = false;
            if let Some(workflow) = state.workflow.as_mut() {
                workflow.active = false;
            }
            state.policy.disable();
            let message =
                "Paused /poke until your next message. The current turn is not cancelled."
                    .to_string();
            state.last_notice = Some(message.clone());
            let data = status_data(session_id, state)?;
            Ok(Some((data, message)))
        });
    }
    if !matches!(action.as_str(), "off" | "stop") {
        return Ok(None);
    }
    update_state(session_id, |state| {
        if command == "poke" {
            state.poke_enabled = false;
            state.rearm_on_user_turn = false;
            state.user_prompt_since_pause = false;
            state.paused_at_unix_secs = None;
            state.paused_todo_fingerprint = None;
            if let Some(workflow) = state.workflow.as_mut() {
                workflow.active = false;
            }
        } else if let Some(workflow) = state.workflow.as_mut().filter(|w| w.kind == command) {
            workflow.active = false;
        } else {
            return status_result(session_id, state).map(Some);
        }
        // Workflow stop disarms its own continuation. Explicit poke mode can
        // still continue independent todos only when no workflow owns them.
        state.policy.disable();
        state.last_notice = Some(format!(
            "Stopped /{command} at the next turn boundary. The current turn is not cancelled."
        ));
        let data = status_data(session_id, state)?;
        Ok(Some((
            data,
            state.last_notice.as_deref().unwrap_or("").to_owned(),
        )))
    })
}

fn launch_prompt(workflow: &Workflow, resume: bool) -> String {
    let aim = if workflow.kind == "refactor" {
        "behavior-preserving refactors, module boundaries, dead code and test isolation"
    } else {
        "high-leverage reliability, UX, tests and measurable performance improvements"
    };
    let focus = workflow
        .focus
        .as_deref()
        .unwrap_or("the repository's highest-leverage safe opportunities");
    let execution = if workflow.plan_only {
        "Plan only. Do not edit files, apply patches, or change git state. Stop after a ranked plan and rationale."
    } else {
        "Implement the strongest safe items and validate meaningful changes. Reassess after each batch. Stop at diminishing returns, do not invent busywork or perform speculative rewrites."
    };
    let review = if workflow.kind == "refactor" && !workflow.plan_only {
        " After a meaningful batch, get one independent read-only review, explicitly forbidding edits or git changes, then address valid findings."
    } else {
        ""
    };
    format!(
        "{} server-owned {} workflow in this session. Inspect the current code and git state. Focus: {focus}. Prioritize {aim}. Read existing todos before updating them into a ranked, scoped plan of 3-7 worthwhile items. {execution}{review} Preserve unrelated work and accurately maintain the todo state.",
        if resume {
            "Resume the persisted"
        } else {
            "Start a"
        },
        workflow.kind
    )
}

/// Structured execution, never arbitrary slash-prompt fallthrough. next_prompt
/// is a server-generated work item that the runtime dispatcher launches on the
/// remote Agent using its normal turn lifecycle after dropping the Agent lock.
pub(super) async fn execute(
    agent: &mut Agent,
    command: &str,
    args: &[String],
) -> Result<(Value, String)> {
    let session_id = agent.session_id().to_string();
    if let Some(result) = control(&session_id, command, args)? {
        return Ok(result);
    }
    if command == "fix" {
        if !args.is_empty() {
            bail!("Usage: /fix");
        }
        let data = agent.recover_runtime_context()?;
        let message = format!(
            "Recovered remote runtime context in session `{session_id}` without clearing history. Repaired {} missing tool outputs and reset provider resume/cache state. {}",
            data["repaired_tool_outputs"],
            data["compaction_message"].as_str().unwrap_or("")
        );
        return Ok((data, message));
    }
    if command == "poke" {
        if !is_poke_restart(args) {
            bail!("Usage: /poke [on|off|status|continue]");
        }
        return update_state(&session_id, |state| {
            state.poke_enabled = true;
            // /poke is an explicit restart, not an implicit budget reset after
            // every model turn. Circuit breakers survive ordinary turns/reload.
            state.policy = todo::followup::FollowUpPolicy::new(true);
            state.last_notice = None;
            if let Some(workflow) = state.workflow.as_mut() {
                workflow.active = true;
            }
            let snapshot = snapshot(&session_id)?;
            let decision = state.policy.decide(&snapshot);
            apply_effects(&session_id, &decision.effects)?;
            let next_prompt = decision.follow_up.as_ref().map(|f| f.message.clone());
            state.last_notice = decision.follow_up.map(|f| f.notice).or(decision.notice);
            let mut data = status_data(&session_id, state)?;
            if let Some(prompt) = next_prompt {
                data["next_prompt"] = json!(prompt);
            }
            let message = state.last_notice.clone().unwrap_or_else(|| {
                "Remote poke enabled. No actionable todo continuation is needed.".into()
            });
            Ok((data, message))
        });
    }
    if !matches!(command, "improve" | "refactor") {
        bail!("Unsupported remote loop command: {command}");
    }
    let resume = args
        .first()
        .is_some_and(|a| matches!(a.as_str(), "resume" | "continue"));
    if args.len() > 1
        && args.first().is_some_and(|a| {
            matches!(
                a.as_str(),
                "status" | "stop" | "off" | "resume" | "continue"
            )
        })
    {
        bail!("Usage: /{command} [focus|plan [focus]|resume|status|stop]");
    }
    update_state(&session_id, |state| {
        if resume {
            let workflow = state
                .workflow
                .as_mut()
                .filter(|w| w.kind == command)
                .context("No persisted workflow of this kind to resume. Start one first.")?;
            workflow.active = true;
        } else {
            let plan_only = args.first().is_some_and(|a| a == "plan");
            let focus_args = if plan_only { &args[1..] } else { args };
            let focus = (!focus_args.is_empty()).then(|| focus_args.join(" "));
            state.workflow = Some(Workflow {
                kind: command.into(),
                plan_only,
                focus,
                active: true,
            });
        }
        let workflow = state
            .workflow
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Workflow was not initialized"))?;
        state.policy = todo::followup::FollowUpPolicy::new(!workflow.plan_only);
        let prompt = launch_prompt(workflow, resume);
        state.last_notice = Some(format!(
            "{} remote /{command}{} workflow.",
            if resume { "Resumed" } else { "Started" },
            if workflow.plan_only { " planning" } else { "" }
        ));
        let mut data = status_data(&session_id, state)?;
        data["next_prompt"] = json!(prompt);
        Ok((data, state.last_notice.as_deref().unwrap_or("").to_owned()))
    })
}

/// Only recent work counts, so an old slow stretch does not nag forever.
const SYNC_WAIT_WINDOW_SECS: i64 = 30 * 60;
/// Gaps longer than this between messages are idle time, not work.
const SYNC_WAIT_IDLE_GAP_MS: u64 = 10 * 60 * 1000;

/// Sync-wait sample over the recent window: tool time spent in waiting tools
/// against active wall time between messages.
pub(super) fn recent_sync_wait(
    messages: &[crate::session::StoredMessage],
    now: chrono::DateTime<chrono::Utc>,
    since: Option<chrono::DateTime<chrono::Utc>>,
) -> todo::sync_wait::SyncWaitSample {
    use crate::message::ContentBlock;
    let window_start = now - chrono::Duration::seconds(SYNC_WAIT_WINDOW_SECS);
    let cutoff = since.map_or(window_start, |since| since.max(window_start));
    let mut tool_names = std::collections::HashMap::new();
    let mut sample = todo::sync_wait::SyncWaitSample::default();
    let mut previous: Option<chrono::DateTime<chrono::Utc>> = None;
    for message in messages {
        for block in message.content.iter() {
            if let ContentBlock::ToolUse { id, name, .. } = block {
                tool_names.insert(id.clone(), name.clone());
            }
        }
        let Some(at) = message.timestamp else {
            continue;
        };
        if at < cutoff {
            previous = Some(at);
            continue;
        }
        if let Some(before) = previous {
            let gap = (at - before).num_milliseconds().max(0) as u64;
            let tool_ms = message.tool_duration_ms.unwrap_or(0);
            // A long foreground tool is work time even past the idle cap.
            sample.active_ms += gap.min(SYNC_WAIT_IDLE_GAP_MS.max(tool_ms));
        }
        previous = Some(at);
        let waited = message.content.iter().any(|block| {
            matches!(block, ContentBlock::ToolResult { tool_use_id, .. }
                if tool_names.get(tool_use_id).is_some_and(|name| todo::sync_wait::is_sync_wait_tool(name)))
        });
        if waited {
            sample.sync_ms += message.tool_duration_ms.unwrap_or(0);
        }
    }
    sample
}

/// Independent of todo follow-ups: when recent work is dominated by tool
/// waits, queue a visible system note for the model and restart the window.
fn maybe_flag_sync_wait(
    agent: &Agent,
    session_id: &str,
    snapshot: &todo::followup::TodoSnapshot,
    event_tx: &mpsc::UnboundedSender<ServerEvent>,
) -> Result<()> {
    let now = chrono::Utc::now();
    let imbalanced = todo::throughput::imbalance_nudge(&snapshot.todos).is_some();
    let flagged = update_state(session_id, |state| {
        let sample = recent_sync_wait(agent.messages(), now, state.sync_wait_flagged_at);
        let note = todo::sync_wait::sync_wait_nudge(&sample, imbalanced);
        if note.is_some() {
            state.sync_wait_flagged_at = Some(now);
        }
        Ok(note.map(|note| (note, sample)))
    })?;
    let Some((note, sample)) = flagged else {
        return Ok(());
    };
    let pct = sample.percent().unwrap_or(0);
    let _ = event_tx.send(ServerEvent::Notification {
        from_session: "runtime".into(),
        from_name: Some("sync wait".into()),
        notification_type: crate::protocol::NotificationType::Message {
            scope: Some("runtime".into()),
            channel: None,
            tldr: None,
        },
        message: format!(
            "⏳ Sync wait flag injected: {pct}% of recent working time spent waiting on tools."
        ),
    });
    agent.queue_soft_interrupt(
        note,
        Vec::new(),
        false,
        jcode_agent_runtime::SoftInterruptSource::System,
    );
    Ok(())
}

fn snapshot(session_id: &str) -> Result<todo::followup::TodoSnapshot> {
    Ok(todo::store::load_snapshot(
        &crate::storage::jcode_dir()?,
        session_id,
    ))
}

fn apply_effects(session_id: &str, effects: &todo::followup::TodoEffects) -> Result<()> {
    if effects.clear_gate_observations {
        todo::clear_gate_observations(session_id)?;
    }
    if effects.mark_long_session_review_delivered {
        todo::take_long_session_review_if_due(session_id)?;
    }
    Ok(())
}

fn continuation_suppression(state: &LoopState) -> Option<String> {
    if state.rearm_on_user_turn && !state.poke_enabled {
        Some("auto-poke is paused. Use /poke to resume now.".into())
    } else if let Some(workflow) = &state.workflow {
        if !workflow.active {
            Some(format!(
                "/{} is stopped. Use /{} resume to continue.",
                workflow.kind, workflow.kind
            ))
        } else if workflow.plan_only {
            Some(format!("/{} is in plan-only mode.", workflow.kind))
        } else {
            None
        }
    } else if !state.poke_enabled {
        Some("auto-poke is off. Use /poke on to enable it.".into())
    } else {
        None
    }
}

fn next_followup(
    state: &mut LoopState,
    snapshot: &todo::followup::TodoSnapshot,
) -> todo::followup::Decision {
    let decision = if let Some(reason) = continuation_suppression(state) {
        if !snapshot
            .todos
            .iter()
            .any(todo::followup::is_incomplete_todo)
        {
            return Default::default();
        }
        todo::followup::Decision {
            notice: Some(format!("Auto-poke skipped: {reason}")),
            ..Default::default()
        }
    } else {
        state.policy.decide_after_turn(snapshot, true)
    };
    state.turns += u64::from(decision.follow_up.is_some());
    state.last_notice = decision
        .follow_up
        .as_ref()
        .map(|f| f.notice.clone())
        .or_else(|| decision.notice.clone());
    decision
}

// Returning the error ends this dispatch. It is not a /poke off command:
// preserve both the user's preference and any concurrent pause or stop.
fn record_followup_error(state: &mut LoopState, error: &dyn std::fmt::Display) {
    if let Some(workflow) = state.workflow.as_mut() {
        if !workflow.active {
            return;
        }
        workflow.active = false;
        state.last_notice = Some(format!(
            "Paused after runtime error: {error}. Use /{} resume after recovery.",
            workflow.kind
        ));
    } else if state.poke_enabled {
        state.last_notice = Some(format!(
            "Follow-up failed: {error}. Auto-poke remains enabled for the next successful turn."
        ));
    }
}

const POLICY_POKE: &str = "The provider flagged the previous request (cyber_policy). Keep going only with permitted work. Respect the restriction, do not repeat completed actions, and stop if nothing safe remains.";

fn reserve_policy_poke(
    agent: &Agent,
    lease: &crate::agent::TurnLease,
    error: &anyhow::Error,
) -> Result<bool> {
    let message = crate::util::format_error_chain(error);
    if !crate::network_retry::is_cyber_policy_error(&message)
        || crate::network_retry::hosted_turn_stop(&message).is_some()
        || lease.was_interrupted(&agent.graceful_shutdown_signal())
        || agent.has_soft_interrupts()
        || agent.last_message_role() != Some(crate::message::Role::User)
    {
        return Ok(false);
    }
    // Native agent loops only receive the last *visible* user prompt. The
    // serverless relay is the exception: it forwards the full native history.
    let provider = agent.provider_handle();
    if provider.owns_agent_loop() && provider.name() != "serverless" {
        return Ok(false);
    }
    initialize_remote_session(
        agent.session_id(),
        crate::config::config().features.auto_poke,
    )?;
    update_state(agent.session_id(), |state| {
        if continuation_suppression(state).is_some() {
            return Ok(false);
        }
        state.turns += 1;
        state.last_notice = Some(POLICY_POKE.into());
        Ok(true)
    })
}

fn publish_skip(session_id: &str, event_tx: &mpsc::UnboundedSender<ServerEvent>, notice: String) {
    crate::logging::info(&format!(
        "Remote continuation paused for session {session_id}: {notice}"
    ));
    if let Err(error) = event_tx.send(ServerEvent::Notification {
        from_session: "runtime".into(),
        from_name: Some("cloud continuation".into()),
        notification_type: crate::protocol::NotificationType::Message {
            scope: Some("runtime".into()),
            channel: None,
            tldr: None,
        },
        message: notice,
    }) {
        crate::logging::debug(&format!(
            "Could not broadcast remote continuation pause for {session_id}: {error}"
        ));
    }
}

/// Run inside the server turn task before releasing its processing guard. Never
/// recursively invokes turn_failover, and rereads durable state each turn so
/// stop/status work from another connection while a model/tool is busy.
#[cfg(test)]
pub(super) async fn run_followups(
    agent: &mut Agent,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> Result<()> {
    let lease = agent.claim_server_turn()?;
    run_reserved_followups(agent, &lease, Ok(()), event_tx).await
}

pub(super) async fn run_reserved_followups(
    agent: &mut Agent,
    lease: &crate::agent::TurnLease,
    mut result: Result<()>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> Result<()> {
    agent.validate_server_turn(lease)?;
    let session_id = agent.session_id().to_string();
    // Unrelated failures must not initialize (or be replaced by errors from)
    // the continuation store. An eligible first error initializes it on demand.
    if result.is_ok() {
        initialize_remote_session(&session_id, crate::config::config().features.auto_poke)?;
    }
    // The original message and all its daemon pokes share this budget. Neither
    // a new tool round nor a successful todo poke can reset it mid-dispatch.
    let mut policy_poke_used = false;
    let mut in_followup = false;
    agent.start_auto_poke_tracking(false);
    loop {
        if let Err(error) = result {
            if !policy_poke_used && reserve_policy_poke(agent, lease, &error)? {
                policy_poke_used = true;
                in_followup = true;
                // A reminder-only turn is persisted and broadcast as [auto] system
                // context. Never resubmit the original prompt, attachments or tools.
                result = super::client_lifecycle::process_reserved_message_streaming_mpsc(
                    agent,
                    lease,
                    "",
                    Vec::new(),
                    Some(POLICY_POKE.into()),
                    event_tx.clone(),
                )
                .await;
                continue;
            }
            if in_followup {
                update_state(&session_id, |state| {
                    record_followup_error(state, &error);
                    Ok(())
                })?;
            }
            return Err(error);
        }
        let mut snapshot = snapshot(&session_id)?;
        if lease.was_interrupted(&agent.graceful_shutdown_signal()) {
            if snapshot
                .todos
                .iter()
                .any(todo::followup::is_incomplete_todo)
            {
                let notice = "Auto-poke skipped: the turn was interrupted.".to_owned();
                update_state(&session_id, |state| {
                    state.last_notice = Some(notice.clone());
                    Ok(())
                })?;
                publish_skip(&session_id, &event_tx, notice);
            }
            return Ok(());
        }
        maybe_flag_sync_wait(agent, &session_id, &snapshot, &event_tx)?;
        snapshot.running_workers = snapshot
            .todos
            .iter()
            .filter_map(|todo| todo.assigned_to.as_ref())
            .filter(|id| {
                id.as_str() != session_id && crate::turn_cancel_registry::has_active_turn(id)
            })
            .cloned()
            .collect();
        // The process-backed task list cannot see durable await_members waits.
        // Keep those verified by the snapshot, replacing only process facts.
        snapshot
            .running_background_tasks
            .retain(|id| id.starts_with(todo::await_dependency::ID_PREFIX));
        snapshot.running_background_tasks.extend(
            crate::background::global()
                .list()
                .await
                .into_iter()
                .filter(|task| {
                    task.session_id == session_id
                        && matches!(task.status, crate::bus::BackgroundTaskStatus::Running)
                })
                .map(|task| task.task_id),
        );
        let current_todo_fp = todo_fingerprint(&session_id);
        let now_secs = now_unix_secs();
        let stalled = agent.auto_poke_stopped();
        let decision = update_state(&session_id, |state| {
            maybe_rearm_paused_state(&session_id, state, now_secs, current_todo_fp.as_deref());
            if stalled && continuation_suppression(state).is_none() {
                state.last_notice = Some(todo::TOOL_FREE_POKE_NOTICE.into());
                return Ok(todo::Decision {
                    notice: state.last_notice.clone(),
                    ..Default::default()
                });
            }
            state
                .policy
                .set_gate_digest_enabled(crate::config::config().features.todo_gate_digest);
            Ok(next_followup(state, &snapshot))
        })?;
        apply_effects(&session_id, &decision.effects)?;
        let Some(followup) = decision.follow_up else {
            if let Some(notice) = decision.notice {
                publish_skip(&session_id, &event_tx, notice);
            }
            return Ok(());
        };
        // Publish continuation as progress, never a terminal event. Every
        // observer sees the same harness decision without dispatching a poke.
        let _ = event_tx.send(ServerEvent::Notification {
            from_session: "runtime".into(),
            from_name: Some("daemon continuation".into()),
            notification_type: crate::protocol::NotificationType::Message {
                scope: Some("runtime".into()),
                channel: None,
                tldr: None,
            },
            message: followup.notice.clone(),
        });
        crate::logging::info(&format!(
            "AUTO_POKE_DECISION owner=daemon session={session_id} action=continue kind={:?}",
            followup.kind
        ));
        // Completion gate state is committed before dispatch so it survives reloads.
        in_followup = true;
        agent.start_auto_poke_tracking(true);
        let attempt = super::client_lifecycle::process_reserved_message_streaming_mpsc(
            agent,
            lease,
            &followup.message,
            Vec::new(),
            None,
            event_tx.clone(),
        )
        .await;
        result = super::turn_failover::retry_turn_with_server_failover(
            agent,
            lease,
            attempt,
            None,
            event_tx.clone(),
        )
        .await;
    }
}

#[cfg(test)]
#[path = "runtime_ssh_loops_tests.rs"]
mod tests;
