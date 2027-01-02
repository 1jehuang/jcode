use super::*;

pub(super) fn foreground_budget() -> Duration {
    Duration::from_millis(crate::config::config().tools.auto_background_timeout_ms)
}

pub(super) fn automatic_handoff_reason(budget: Duration) -> String {
    format!("automatically after {} seconds", budget.as_secs_f64())
}

/// A handle in the runtime is not a receipt from an SDK client or worker. Keep
/// the waiter alive until the owner confirms the result (or reports loss).
/// Explicit background bash is admitted by the task manager itself, and an
/// execution worker may still acknowledge its own user-requested handoff.
pub(in crate::agent) fn requires_receipt(session: &str, name: &str) -> bool {
    let name = Registry::resolve_tool_name_for_session(session, name);
    matches!(name, "batch" | "codemode")
        || (name == "env" && crate::tool::remote_exec::reserved_worker_scope(session))
        || crate::tool::sdk::custom(session, name)
        || crate::tool::remote_exec::routes(name, session)
}

pub(super) fn auto_background_allowed(name: &str, input: &serde_json::Value) -> bool {
    // Human decisions belong to the live turn that owns the response channel.
    name != "ask_user" && !is_bg_wait(name, input)
}

pub(super) fn is_bg_wait(name: &str, input: &serde_json::Value) -> bool {
    name == "bg" && input.get("action").and_then(|value| value.as_str()) == Some("wait")
}

/// Name a handed-off task after the call's `intent`, so wait rows read
/// "Waiting for Run parser tests" instead of "Waiting for bash".
pub(super) fn handoff_display_name(input: &serde_json::Value) -> Option<String> {
    let intent = input.get("intent")?.as_str()?;
    let intent = intent.split_whitespace().collect::<Vec<_>>().join(" ");
    (!intent.is_empty()).then(|| crate::util::truncate_str(&intent, 28).to_string())
}

/// Only shell tools define notify/wake as this task's delivery flags.
pub(super) fn handoff_delivery(
    session: &str,
    name: &str,
    input: &serde_json::Value,
) -> (bool, bool) {
    let resolved = Registry::resolve_tool_name_for_session(session, name);
    if crate::tool::sdk::custom(session, resolved) || !matches!(resolved, "bash" | "remote_exec") {
        return (true, true);
    }
    let flag = |key: &str| input.get(key).and_then(serde_json::Value::as_bool);
    let notify = flag("notify").unwrap_or(true);
    (notify, flag("wake").unwrap_or(notify))
}

pub(in crate::agent) fn has_user_prompt(queue: &SoftInterruptQueue) -> bool {
    queue
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|m| {
            matches!(
                m.source,
                SoftInterruptSource::User | SoftInterruptSource::JarvisUser
            )
        })
}

/// ASAP is a user interleave (not necessarily `urgent`). Subscribe before
/// checking the queue so input during tool startup cannot miss the wakeup.
/// Recheck after waking in case the sender retracted the message.
pub(super) async fn user_prompt(session: &str, queue: &SoftInterruptQueue) {
    loop {
        let arrived = crate::wait_registry::user_input_arrived(session);
        if has_user_prompt(queue) {
            return;
        }
        arrived.await;
    }
}

pub(super) const PROMPT_REASON: &str = "to respond to a new user message";

type ToolHandle = tokio_util::task::AbortOnDropHandle<Result<crate::tool::ToolOutput>>;

/// Stop only the waiter, never the underlying task. This also covers a
/// prompt queued before bg wait could subscribe to the session signal.
pub(super) fn stop_wait(work: &ToolHandle) -> crate::tool::ToolOutput {
    work.abort();
    crate::tool::ToolOutput::new(
        "Wait ended for a new user message. Background tasks were not cancelled. Respond to the user first, then wait again if needed.",
    )
}

pub(super) struct SpawnedTool {
    pub handle: ToolHandle,
    pub bash_handoff: Option<tokio::sync::oneshot::Sender<String>>,
    /// Fired by the call itself, for example at an explicit shell deadline.
    pub handoff: InterruptSignal,
    /// Tells the running call which background task adopted it.
    pub task_owner: tokio::sync::watch::Sender<Option<String>>,
}

// Both executors preserve one independently running task across handoff.
/// A foreground worker can lose its receipt before the parent gets to join it.
/// Capture only this turn's weak reporter, not a detached background task's.
pub(super) fn spawn_owned_tool(
    registry: Registry,
    name: &str,
    input: serde_json::Value,
    ctx: ToolContext,
    foreground: bool,
) -> Result<SpawnedTool> {
    let report = foreground
        .then(jcode_serverless::gateway::LiveTurnProgress::failure_reporter)
        .flatten()
        .map(|report| Arc::new(report) as crate::tool::ReceiptReporter);
    let session = ctx.session_id.clone();
    let tool_name = name.to_owned();
    // Local Bash can already return a task (explicit start, timeout or reload).
    // Ask it to promote the process itself. Adopting the launcher would give
    // the caller an ID whose "result" is another handoff, not a process exit.
    let bash = Registry::resolve_tool_name_for_session(&session, name) == "bash";
    let (bash_handoff, request) = (!foreground && bash)
        .then(tokio::sync::oneshot::channel)
        .unzip();
    // A nested call never inherits a coordinator's right to hand off. Only
    // the matching remote receipt can arm this listener after admission.
    let remote_handoff = (foreground && bash && ctx.execution_mode == ToolExecutionMode::AgentTurn)
        .then(|| jcode_serverless::gateway::LiveBashHandoff::capture(&session, &ctx.tool_call_id))
        .flatten();
    let call = crate::tool::FOREGROUND_RECEIPTS.scope(report, async move {
        registry.execute(&tool_name, input, ctx).await
    });
    let call = crate::tool::bash::AGENT_HANDOFF.scope(request.into(), call);
    let call = crate::tool::remote_exec::LIVE_BASH_HANDOFF.scope(remote_handoff.into(), call);
    let call = crate::tool::inline_html::for_call(&session, name, call);
    let handoff = InterruptSignal::new();
    let (task_owner, handle) = if foreground {
        // The caller never hands off a tool whose receipt it needs. Without an
        // outer owner, nested shells keep their own timeout promotion.
        let (task_owner, _) = tokio::sync::watch::channel(None);
        let handle = crate::runtime_activity::spawn_session(&session, call);
        (task_owner, handle)
    } else {
        let (task_owner, call) = crate::tool::handoff::scope_with_task(call, handoff.clone());
        let handle = crate::runtime_activity::spawn_session(&session, call);
        (task_owner, handle)
    };
    let handle =
        handle.ok_or_else(|| anyhow::anyhow!("Session transfer in progress; tool not accepted"))?;
    Ok(SpawnedTool {
        handle: ToolHandle::new(handle),
        bash_handoff,
        handoff,
        task_owner,
    })
}

/// A reload can arrive either before or during a local Bash handoff. Allow
/// the shell to persist its running child, but never hold up shutdown forever.
pub(super) async fn join_bash_handoff(
    work: &mut ToolHandle,
    shutdown: &InterruptSignal,
) -> Option<Result<crate::tool::ToolOutput>> {
    tokio::select! {
        biased;
        result = &mut *work => Some(joined_tool(result)),
        _ = shutdown.notified() => {
            match tokio::time::timeout(Duration::from_millis(750), work).await {
                Ok(result) => Some(joined_tool(result)),
                Err(_) => {
                    crate::logging::debug("Bash handoff exceeded the reload grace period");
                    None
                }
            }
        },
    }
}

/// SDK callbacks and nonstreaming turns use the same policy as TUI turns.
pub(in crate::agent) async fn execute_with_background(
    registry: Registry,
    name: String,
    input: serde_json::Value,
    ctx: ToolContext,
    queue: SoftInterruptQueue,
) -> Result<crate::tool::ToolOutput> {
    execute_with_background_budget(registry, name, input, ctx, queue, foreground_budget()).await
}

async fn execute_with_background_budget(
    registry: Registry,
    name: String,
    input: serde_json::Value,
    ctx: ToolContext,
    queue: SoftInterruptQueue,
    budget: Duration,
) -> Result<crate::tool::ToolOutput> {
    let session_id = ctx.session_id.clone();
    let adopted_name = Registry::resolve_tool_name_for_session(&session_id, &name).to_owned();
    let foreground = requires_receipt(&session_id, &name);
    let auto_background = !foreground && auto_background_allowed(&name, &input);
    let waiting = !foreground && is_bg_wait(&name, &input);
    let display_name = handoff_display_name(&input);
    let (notify, wake) = handoff_delivery(&session_id, &name, &input);
    let started = tokio::time::Instant::now();
    let SpawnedTool {
        handle: mut work,
        bash_handoff,
        handoff,
        task_owner,
    } = spawn_owned_tool(registry, &name, input, ctx, foreground)?;
    let reason = tokio::select! {
        biased;
        result = &mut work => return joined_tool(result),
        _ = user_prompt(&session_id, &queue), if auto_background || waiting => {
            if waiting {
                return Ok(stop_wait(&work));
            }
            PROMPT_REASON.to_string()
        }
        // The call's own request (an explicit shell deadline) can precede the budget.
        _ = handoff.notified(), if !foreground => automatic_handoff_reason(started.elapsed()),
        _ = tokio::time::sleep(budget), if auto_background && !budget.is_zero() => automatic_handoff_reason(budget),
    };
    if let Some(request) = bash_handoff {
        // An explicit launch or a concurrent completion may already have won.
        // In all cases the original call returns the authoritative result.
        if request.send(reason).is_err() {
            crate::logging::debug(
                "Bash handoff listener closed, awaiting the original tool result",
            );
        }
        return joined_tool(work.await);
    }
    let info = adopt_tool_with_progress(
        &adopted_name,
        display_name,
        &session_id,
        (notify, wake),
        work.detach(),
        task_owner,
    )
    .await;
    Ok(crate::tool::ToolOutput::new(format!(
        "Tool '{}' was moved to background {} (task_id: {}).\n\n{}\n{}",
        name,
        reason,
        info.task_id,
        crate::tool::background_delivery_notice(wake),
        crate::tool::BACKGROUND_WAIT_GUIDANCE
    )))
}

/// A panic or abort is not proof that a tool failed before its side effect.
pub(super) fn joined_tool(
    result: std::result::Result<Result<crate::tool::ToolOutput>, tokio::task::JoinError>,
) -> Result<crate::tool::ToolOutput> {
    result.unwrap_or_else(|_| {
        Err(crate::tool::remote_exec::UnknownToolOutcome::new(
            "The tool task stopped before returning a result.",
        )
        .into())
    })
}

pub(super) async fn adopt_tool_with_progress(
    name: &str,
    display_name: Option<String>,
    session_id: &str,
    delivery: (bool, bool),
    handle: tokio::task::JoinHandle<Result<crate::tool::ToolOutput>>,
    task_owner: tokio::sync::watch::Sender<Option<String>>,
) -> crate::background::BackgroundTaskInfo {
    let (notify, wake) = delivery;
    let info = crate::background::global()
        .adopt_with_options(name, display_name, session_id, notify, wake, handle)
        .await;
    task_owner.send_replace(Some(info.task_id.clone()));
    info
}

/// Returns true for an automatic handoff, false for a user/reload signal.
pub(super) async fn wait_for_tool_handoff(
    bg: &InterruptSignal,
    shutdown: &InterruptSignal,
    auto_background: bool,
    budget: Duration,
) -> bool {
    tokio::select! {
        biased;
        _ = shutdown.notified() => false,
        _ = bg.notified() => false,
        _ = tokio::time::sleep(budget), if auto_background && !budget.is_zero() => true,
    }
}

#[cfg(test)]
#[path = "turn_streaming_mpsc_handoff_tests.rs"]
mod handoff_tests;

pub(super) fn reload_interrupted_tool_result(tc: &ToolCall, elapsed_secs: f64) -> (String, bool) {
    if tc.name == "selfdev" {
        return ("Reload initiated. Process restarting...".to_string(), false);
    }

    let action = tc
        .input
        .get("action")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let is_wait_like =
        (tc.name == "bg" && action == "wait") || (tc.name == "swarm" && action == "await_members");

    if is_wait_like {
        let input = serde_json::to_string(&tc.input).unwrap_or_else(|_| "{}".to_string());
        let fate = if tc.name == "bg" {
            "Bash commands keep running across reloads, but other in-process tasks that did not finish within the reload grace period were stopped."
        } else {
            "The awaited agents may still be running."
        };
        return (
            format!(
                "[Tool '{}' wait interrupted by server reload after {:.1}s. {} Resume the wait with the same input to check the final status. Do not restart the underlying work. Input: {}]",
                tc.name, elapsed_secs, fate, input
            ),
            false,
        );
    }

    (
        format!(
            "[Tool '{}' interrupted by server reload after {:.1}s]",
            tc.name, elapsed_secs
        ),
        true,
    )
}

/// Called only after automatic continuations have been exhausted.
pub(super) fn incomplete_turn_stop(stop_reason: Option<&str>) -> Option<ServerEvent> {
    let reason = stop_reason?;
    if Agent::should_continue_after_stop_reason(reason)
        || Agent::is_stranded_tool_use_stop(Some(reason))
    {
        Some(ServerEvent::TurnStopped {
            reason: crate::protocol::TurnStopReason::LimitReached,
            message: format!(
                "The provider stopped with {reason} after automatic continuation attempts were exhausted. Output may be incomplete."
            ),
            provider_stop_reason: Some(reason.to_string()),
        })
    } else {
        None
    }
}

#[cfg(all(test, unix))]
#[path = "handoff_exit_status_tests.rs"]
mod exit_status_tests;
