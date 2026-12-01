//! Purpose: Ask the attached client (an ACP host) to approve gated tool calls before they run.
//! Invariants: Off unless a client enabled it for the session; a client that cannot answer rejects the call.
use super::{ClientInputRequest, ToolApprovalInputRequest, ToolContext, ToolExecutionMode};
use anyhow::Result;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};
use tokio::sync::mpsc::UnboundedSender;

static SESSIONS: LazyLock<RwLock<HashSet<String>>> = LazyLock::new(Default::default);
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

/// Route this session's approvals to its client (`set_tool_approval`).
pub fn set_enabled(session_id: &str, enabled: bool) {
    let mut sessions = SESSIONS.write().unwrap_or_else(|e| e.into_inner());
    if enabled {
        sessions.insert(session_id.to_string());
    } else {
        sessions.remove(session_id);
    }
}

pub fn enabled(session_id: &str) -> bool {
    SESSIONS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains(session_id)
}

/// Ask the client behind `client`. False when nobody can answer.
pub async fn ask(
    client: Option<&UnboundedSender<ClientInputRequest>>,
    tool_call_id: String,
    tool_name: String,
    input: Value,
) -> bool {
    let Some(client) = client else {
        return false;
    };
    let (response_tx, response) = tokio::sync::oneshot::channel();
    let request = ToolApprovalInputRequest {
        request_id: format!(
            "tool-approval-{}",
            NEXT_REQUEST.fetch_add(1, Ordering::Relaxed)
        ),
        tool_call_id,
        tool_name,
        input,
        response_tx,
    };
    client
        .send(ClientInputRequest::ToolApproval(request))
        .is_ok()
        && response.await == Ok(true)
}

/// Registry gate, after input transforms and hooks: an agent's gated call
/// waits for the client's answer.
pub(super) async fn admit(
    name: &str,
    input: &Value,
    ctx: &ToolContext,
    custom: bool,
) -> Result<()> {
    if ctx.execution_mode != ToolExecutionMode::AgentTurn
        || !enabled(&ctx.session_id)
        || !super::policy::requires_client_approval(name, input, custom)
    {
        return Ok(());
    }
    let allowed = ask(
        ctx.stdin_request_tx.as_ref(),
        ctx.tool_call_id.clone(),
        name.to_string(),
        input.clone(),
    )
    .await;
    anyhow::ensure!(allowed, "The user rejected this {name} call.");
    Ok(())
}

/// Approver for tools a provider runs itself (Claude Code), when enabled.
pub fn approver(
    session_id: &str,
    client: Option<UnboundedSender<ClientInputRequest>>,
) -> Option<jcode_provider_core::ToolApprover> {
    let client = client.filter(|_| enabled(session_id))?;
    Some(Arc::new(move |tool_call_id, tool_name, input| {
        let client = client.clone();
        Box::pin(async move { ask(Some(&client), tool_call_id, tool_name, input).await })
    }))
}

#[cfg(test)]
#[path = "client_approval_tests.rs"]
mod tests;
