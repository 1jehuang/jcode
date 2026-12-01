//! Purpose: Ask the attached client (an ACP host) to approve gated tool calls before they run.
//! Invariants: Off unless a connection routed the session's approvals to itself; an unanswerable request rejects.
use super::{ClientInputRequest, ToolApprovalInputRequest, ToolContext, ToolExecutionMode};
use anyhow::Result;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};
use tokio::sync::mpsc::UnboundedSender;

type Client = UnboundedSender<ClientInputRequest>;

/// Session id -> the connection that answers its approvals. Kept apart from
/// the Agent, whose input channel may belong to another attached client.
static ROUTES: LazyLock<RwLock<HashMap<String, Client>>> = LazyLock::new(Default::default);
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

/// Route this session's approvals to `client` (`set_tool_approval`).
pub fn route(session_id: &str, client: Client) {
    ROUTES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(session_id.to_string(), client);
}

/// Stop routing to `client`; a newer connection's route stays.
pub fn unroute(session_id: &str, client: &Client) {
    let mut routes = ROUTES.write().unwrap_or_else(|e| e.into_inner());
    if routes
        .get(session_id)
        .is_some_and(|current| current.same_channel(client))
    {
        routes.remove(session_id);
    }
}

fn client(session_id: &str) -> Option<Client> {
    ROUTES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .cloned()
}

/// Ask `client`. False when nobody answers.
async fn ask(client: &Client, tool_call_id: String, tool_name: String, input: Value) -> bool {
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
        || !super::policy::requires_client_approval(name, input, custom)
    {
        return Ok(());
    }
    let Some(client) = client(&ctx.session_id) else {
        return Ok(());
    };
    let allowed = ask(
        &client,
        ctx.tool_call_id.clone(),
        name.to_string(),
        input.clone(),
    )
    .await;
    anyhow::ensure!(allowed, "The user rejected this {name} call.");
    Ok(())
}

/// Approver for tools a provider runs itself (Claude Code), while routed.
pub fn approver(session_id: &str) -> Option<jcode_provider_core::ToolApprover> {
    client(session_id)?;
    let session_id = session_id.to_string();
    Some(Arc::new(move |tool_call_id, tool_name, input| {
        // Resolved per call: the answering connection may have changed.
        let client = client(&session_id);
        Box::pin(async move {
            match client {
                Some(client) => ask(&client, tool_call_id, tool_name, input).await,
                None => false,
            }
        })
    }))
}

#[cfg(test)]
#[path = "client_approval_tests.rs"]
mod tests;
