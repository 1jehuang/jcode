use super::*;

pub(super) fn foreground_budget() -> Duration {
    Duration::from_millis(crate::config::config().tools.auto_background_timeout_ms)
}

pub(super) fn automatic_handoff_reason(budget: Duration) -> String {
    format!("automatically after {} seconds", budget.as_secs_f64())
}

pub(super) fn auto_background_allowed(name: &str, input: &serde_json::Value) -> bool {
    // Human decisions belong to the live turn that owns the response channel.
    name != "ask_user"
        && !(name == "bg" && input.get("action").and_then(|value| value.as_str()) == Some("wait"))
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

/// SDK callbacks and nonstreaming turns use the same policy as TUI turns.
pub(in crate::agent) async fn execute_with_background(
    registry: Registry,
    name: String,
    input: serde_json::Value,
    ctx: ToolContext,
) -> Result<crate::tool::ToolOutput> {
    execute_with_background_budget(registry, name, input, ctx, foreground_budget()).await
}

async fn execute_with_background_budget(
    registry: Registry,
    name: String,
    input: serde_json::Value,
    ctx: ToolContext,
    budget: Duration,
) -> Result<crate::tool::ToolOutput> {
    let auto_background = auto_background_allowed(&name, &input);
    let session_id = ctx.session_id.clone();
    let tool_name = name.clone();
    let display_name = handoff_display_name(&input);
    let (notify, wake) = handoff_delivery(&session_id, &name, &input);
    let started = tokio::time::Instant::now();
    let (handoff, task_owner, mut work) =
        spawn_owned_tool(&session_id, registry, tool_name, input, ctx)?;
    tokio::select! {
        biased;
        result = &mut work => result.map_err(|e| anyhow::anyhow!("Tool task panicked: {}", e))?,
        _ = async {
            tokio::select! {
                _ = handoff.notified() => {},
                _ = tokio::time::sleep(budget), if auto_background && !budget.is_zero() => {},
            }
        } => {
            let info = adopt_tool_with_progress(
                &name, display_name, &session_id, (notify, wake), work, task_owner,
            ).await;
            Ok(crate::tool::ToolOutput::new(format!(
                "Tool '{}' was moved to background {} (task_id: {}).\n\n{}\n{}",
                name, automatic_handoff_reason(if handoff.is_set() { started.elapsed() } else { budget }), info.task_id, crate::tool::background_delivery_notice(wake), crate::tool::BACKGROUND_WAIT_GUIDANCE
            )))
        }
    }
}

type OwnedTool = (
    InterruptSignal,
    tokio::sync::watch::Sender<Option<String>>,
    tokio::task::JoinHandle<Result<crate::tool::ToolOutput>>,
);

// Both executors preserve one independently running task across handoff.
pub(super) fn spawn_owned_tool(
    session_id: &str,
    registry: Registry,
    name: String,
    input: serde_json::Value,
    ctx: ToolContext,
) -> Result<OwnedTool> {
    let handoff = InterruptSignal::new();
    let (task_owner, call) = crate::tool::handoff::scope_with_task(
        async move { registry.execute(&name, input, ctx).await },
        handoff.clone(),
    );
    let work = crate::runtime_activity::spawn_session(session_id, call)
        .ok_or_else(|| anyhow::anyhow!("Session transfer in progress; tool not accepted"))?;
    Ok((handoff, task_owner, work))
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
                "[Tool '{}' wait interrupted by server reload after {:.1}s. {} Rerun the same tool call to resume the wait and see the final status. Input: {}]",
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
