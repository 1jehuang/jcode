//! Routed tool admission and foreground-to-background receipt handoff.
use super::{
    BACKGROUND_COMMAND_TIMEOUT_MS, BASH_WIRE_BUDGET, legacy_bash, mobile_device, receive_call,
    receive_watched, reserved_worker_scope, submit_call, submit_with_budget, transport,
    worker_foreground,
};
use crate::tool::{BACKGROUND_WAIT_GUIDANCE, Registry, ToolContext, ToolOutput, bash, codemode};
use anyhow::Result;
use jcode_serverless::gateway::LiveBashHandoff;
use serde_json::Value;

tokio::task_local! {
    pub(crate) static LIVE_BASH_HANDOFF: std::cell::Cell<Option<LiveBashHandoff>>;
}

// The user action must not make a task that the turn is forbidden to access.
fn manual_handoff(registry: &Registry, session: &str) -> Option<LiveBashHandoff> {
    let Ok(Some(handoff)) = LIVE_BASH_HANDOFF.try_with(std::cell::Cell::take) else {
        // A call outside the issuing turn, or a second take, has no authority.
        return None;
    };
    (registry.turn_allows("bg")
        && registry
            .tools
            .try_read()
            .is_ok_and(|tools| tools.contains_key("bg"))
        && registry.mcp_identity_for_alias("bg").is_none()
        && !crate::tool::sdk::custom(session, "bg")
        && crate::tool::creation_allows(session, "bg")
        && registry.check_builtin_policy(session, "bg").is_ok())
    .then_some(handoff)
}

// Protocol tests without a registry have no authority to read device files.
#[cfg(test)]
pub(crate) async fn execute(name: &str, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
    execute_registered(&Registry::empty(), name, input, ctx).await
}

/// Run one routed tool call in the execution environment.
pub(crate) async fn execute_registered(
    registry: &Registry,
    name: &str,
    input: Value,
    ctx: &ToolContext,
) -> Result<ToolOutput> {
    let start_by = if name == "bash" {
        // Never make malformed input executable by overwriting its timeout.
        let requested = input.get("timeout").filter(|t| !t.is_null());
        anyhow::ensure!(requested.is_none_or(Value::is_u64), "invalid Bash timeout");
        let background = input.get("run_in_background").filter(|v| !v.is_null());
        anyhow::ensure!(
            background.is_none_or(Value::is_boolean),
            "invalid Bash background flag"
        );
        if background.and_then(Value::as_bool) == Some(true) {
            return execute_background(registry, input, ctx, None, None, None).await;
        }
        let timeout_ms = bash::foreground_timeout_ms(requested.and_then(Value::as_u64));
        // Both frame writes are outside the worker's own foreground timer.
        let start_by = codemode::bash_start_deadline(
            std::time::Duration::from_millis(timeout_ms) + BASH_WIRE_BUDGET,
        )?;
        // A script's admission deadline still applies, but the gateway can
        // own its receipt after the soft wait. Shared devices have hard stops.
        if reserved_worker_scope(&ctx.session_id) && input.is_object() {
            let handoff = manual_handoff(registry, &ctx.session_id);
            if !mobile_device::routed(&ctx.session_id) || handoff.is_some() {
                return execute_background(
                    registry,
                    input,
                    ctx,
                    Some(timeout_ms),
                    start_by,
                    handoff,
                )
                .await;
            }
        }
        start_by
    } else {
        None
    };
    call(name, input, ctx, start_by).await
}

/// Keep Bash in the foreground on the worker. Only the gateway can hand its
/// receipt to a task that this session can actually inspect, wait on or cancel.
async fn execute_background(
    registry: &Registry,
    mut input: Value,
    ctx: &ToolContext,
    foreground_ms: Option<u64>,
    start_by: Option<tokio::time::Instant>,
    handoff: Option<LiveBashHandoff>,
) -> Result<ToolOutput> {
    let flag =
        |key: &str, default: bool| input.get(key).and_then(Value::as_bool).unwrap_or(default);
    let wake = flag("wake", false);
    let notify = flag("notify", true) || wake;
    let text = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let display_name =
        crate::util::truncate_str(text("intent").or(text("command")).unwrap_or("bash"), 28)
            .to_string();
    // A foreground timeout is a soft wait. An explicit background timeout
    // is a runtime limit. Only a worker offering terminal receipts can use
    // the latter without silently handing the job to its own manager.
    let managed = mobile_device::routed(&ctx.session_id);
    let terminal_ms = (!managed).then(|| {
        let max = bash::MAX_TERMINAL_TIMEOUT_MS;
        match foreground_ms {
            Some(_) => max,
            None => input
                .get("timeout")
                .and_then(Value::as_u64)
                .unwrap_or(max)
                .clamp(1, max),
        }
    });
    // Keep the original hard limit until the accepting socket can check it.
    let scoped = reserved_worker_scope(&ctx.session_id);
    // For a managed foreground call the original timeout is a hard stop.
    // A swipe can move the waiter, never rewrite or extend that deadline.
    if !scoped || (managed && foreground_ms.is_none()) {
        worker_foreground(&mut input);
    }
    let mut legacy = false;
    let mut user_ack = None;
    let handle = if scoped {
        let watch = legacy_bash::Watch::permitted(registry, &ctx.session_id);
        // Never report a background task, or let it follow a later binding,
        // if there was no worker when the model actually requested Bash.
        let request = admit(
            submit_with_budget("bash", input, ctx, terminal_ms),
            start_by,
        )
        .await?;
        legacy = terminal_ms.is_some() && request.terminal_ms.is_none();
        let mut watch = watch.filter(|_| legacy);
        let full_wait = legacy && foreground_ms == Some(BACKGROUND_COMMAND_TIMEOUT_MS);
        let running = if full_wait {
            // Preserve the wire reserve. At the legacy maximum only promote
            // automatically when the device confirms it still owns live work.
            watch.as_mut().map(legacy_bash::Watch::on_running)
        } else {
            None
        };
        let session = ctx.session_id.clone();
        // Keep ownership until the foreground budget expires. Moving this
        // *same* future preserves both the issuing socket and the original
        // reply deadline. Dropping it before adoption still sends Cancel.
        let mut receipt = Box::pin(async move { receive_watched(request, &session, watch).await });
        if let Some(ms) = foreground_ms {
            tokio::select! {
                biased;
                result = &mut receipt => return result,
                Some(ack) = async { handoff?.requested(&ctx.session_id, &ctx.tool_call_id).await } => user_ack = Some(ack),
                // A dropped watcher is not confirmation. Keep awaiting the receipt.
                Some(Ok(())) = async { Some(running?.await) } => {},
                _ = tokio::time::sleep(std::time::Duration::from_millis(ms)), if !managed && !full_wait => {},
            }
        }
        tokio::spawn(receipt)
    } else {
        let task_ctx = ctx.clone();
        tokio::spawn(async move { call("bash", input, &task_ctx, None).await })
    };
    let info = crate::background::global()
        .adopt_with_options(
            "bash",
            Some(display_name.clone()),
            &ctx.session_id,
            notify,
            wake,
            handle,
        )
        .await;
    let manual = user_ack.is_some();
    // A dropped HTTP response must not cancel or reissue the adopted call.
    if let Some(ack) = user_ack
        && ack.send(()).is_err()
    {
        crate::logging::debug("Bash handoff response closed after task adoption");
    }
    if start_by.is_some() {
        // Report the trusted manager ID, not text supplied by JS or a worker.
        codemode::record_bash_handoff(&info.task_id);
    }
    let delivery = if scoped && notify {
        if registry.turn_allows("todo") && !ctx.session_id.starts_with("gateway-swarm:::") {
            "For automatic resume after replying, link this task ID to each dependent todo via waiting_on. Hosted wake alone does not start a new turn."
        } else {
            "Hosted wake alone does not start a new turn. Wait for the receipt before ending this turn if needed."
        }
    } else if wake {
        "The agent will be woken when the task completes."
    } else if notify {
        "You will be notified when the task completes."
    } else {
        "Notifications disabled."
    };
    let reason = match foreground_ms {
        Some(_) if manual => "Command moved to background by the user. Wait for the original command's result using this task ID; do not rerun it.".into(),
        Some(ms) => format!(
            "Foreground wait ended after {ms}ms. The original command's result is pending in background. Wait for this task; do not rerun the command."
        ),
        None if legacy => format!(
            "Command started in background as requested. This worker may lose the final result after {BACKGROUND_COMMAND_TIMEOUT_MS} ms. Wait for this task and do not rerun the command. For longer jobs, update and reconnect the worker first."
        ),
        None => "Command started in background as requested.".into(),
    };
    Ok(ToolOutput::new(format!(
        "{reason}\n\nTask ID: {}\nName: {display_name}\n\n{delivery}\n\n{}",
        info.task_id, BACKGROUND_WAIT_GUIDANCE
    ))
    .with_metadata(serde_json::json!({
        "background": true,
        "task_id": info.task_id,
        "display_name": display_name,
        "timeout_promoted": foreground_ms.is_some() && !manual,
        "user_promoted": manual,
        "foreground_timeout_ms": foreground_ms,
    })))
}

async fn call(
    name: &str,
    input: Value,
    ctx: &ToolContext,
    start_by: Option<tokio::time::Instant>,
) -> Result<ToolOutput> {
    let request = admit(submit_call(name, input, ctx), start_by).await?;
    receive_call(request, &ctx.session_id).await
}

// Admission can await a probe or reconnect. There is no await after enqueue
// in submit_with_budget. Never race an already submitted call's receipt.
async fn admit(
    submit: impl Future<Output = Result<transport::Request>>,
    start_by: Option<tokio::time::Instant>,
) -> Result<transport::Request> {
    let Some(deadline) = start_by else {
        return submit.await;
    };
    tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline) => anyhow::bail!(codemode::BASH_NOT_RUN),
        result = submit => result,
    }
}
