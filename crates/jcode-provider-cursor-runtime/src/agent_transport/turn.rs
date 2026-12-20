use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use jcode_provider_core::NativeToolResult;
use tokio::time::Instant;

use crate::wire;

/// Only an explicit auth rejection *before* the first AgentServerMessage can
/// authorize a new Run. Never infer replay safety from arbitrary error text.
#[derive(Debug)]
pub(crate) struct PreAcceptanceAuth(String);

impl std::fmt::Display for PreAcceptanceAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PreAcceptanceAuth {}

pub(super) fn check_status(status: http::StatusCode) -> Result<()> {
    if !status.is_success() {
        let message = format!("Cursor agent request failed with HTTP {status}");
        if status == http::StatusCode::UNAUTHORIZED {
            return Err(PreAcceptanceAuth(message).into());
        }
        bail!(message);
    }
    Ok(())
}

struct PendingCall {
    id: u32,
    exec_id: String,
    deadline: Instant,
}

pub(super) struct Turn {
    accepted: bool,
    pub got_text: bool,
    pub last_progress: Instant,
    pending: HashMap<String, PendingCall>,
    // Keep identities even after delivery: a retransmission must not execute
    // the tool twice, even if Cursor changed the envelope around the MCP call.
    message_ids: HashSet<u32>,
    exec_ids: HashSet<String>,
    tool_call_ids: HashSet<String>,
}

impl Turn {
    pub fn new() -> Self {
        Self {
            accepted: false,
            got_text: false,
            last_progress: Instant::now(),
            pending: HashMap::new(),
            message_ids: HashSet::new(),
            exec_ids: HashSet::new(),
            tool_call_ids: HashSet::new(),
        }
    }

    pub fn accept(&mut self) {
        self.accepted = true;
    }

    pub fn begin_call(
        &mut self,
        stream_uuid: &str,
        id: u32,
        exec_id: String,
        tool_call_id: String,
    ) -> Result<String> {
        self.accept();
        ensure!(
            id != 0 || !exec_id.trim().is_empty(),
            "Cursor native tool call has no request ID"
        );
        ensure!(
            (id == 0 || self.message_ids.insert(id))
                && (exec_id.is_empty() || self.exec_ids.insert(exec_id.clone()))
                && (tool_call_id.is_empty() || self.tool_call_ids.insert(tool_call_id)),
            "Duplicate Cursor native tool call ID"
        );
        let request_id = format!("{stream_uuid}:{id}:{exec_id}");
        self.pending.insert(
            request_id.clone(),
            PendingCall {
                id,
                exec_id,
                deadline: Instant::now() + Duration::from_secs(300),
            },
        );
        Ok(request_id)
    }

    pub fn send_receipt(
        &mut self,
        receipt: NativeToolResult,
        send: impl FnOnce(Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        // Use the original wire identity. Do not parse a caller-supplied ID or
        // fall back to some other call when a callback is late or malformed.
        let call = self
            .pending
            .get(&receipt.request_id)
            .context("Unexpected or duplicate Cursor native tool result")?;
        ensure!(
            Instant::now() < call.deadline,
            "Late Cursor native tool result"
        );
        let text = match (
            receipt.msg_type,
            receipt.is_error,
            receipt.result.output,
            receipt.result.error,
        ) {
            ("native_tool_result", false, Some(output), None) => output,
            ("native_tool_result", true, None, Some(error)) => error,
            _ => bail!("Malformed Cursor native tool result"),
        };
        let redacted = jcode_base::message::redact_secrets(&text);
        let result =
            wire::encode_mcp_success_result(call.id, &call.exec_id, &redacted, receipt.is_error);
        send(wire::connect_frame(
            &wire::encode_agent_client_exec_message(&result),
        ))
        .context("Failed to send Cursor native tool result")?;
        self.pending.remove(&receipt.request_id);
        self.last_progress = Instant::now();
        self.got_text = false;
        Ok(())
    }

    pub fn deadline(&self) -> Instant {
        // Neither heartbeats nor activity on another call can postpone the
        // deadline of a missing receipt. Allow longer pauses before text.
        self.pending
            .values()
            .map(|call| call.deadline)
            .min()
            .unwrap_or_else(|| {
                self.last_progress + Duration::from_secs(if self.got_text { 30 } else { 120 })
            })
    }

    pub fn check_pending(&self) -> Result<()> {
        ensure!(
            self.pending.is_empty(),
            "Cursor agent still waiting for {} native tool result(s)",
            self.pending.len()
        );
        Ok(())
    }

    pub fn terminal(&self, payload: &[u8]) -> Result<()> {
        let trailer: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(payload).context("Invalid Cursor agent terminal frame")?;
        if let Some(error) = trailer.get("error") {
            let err = anyhow!("Cursor agent stream error: {error}");
            if !self.accepted && crate::cursor_auth::error_indicates_not_logged_in(&err) {
                return Err(PreAcceptanceAuth(err.to_string()).into());
            }
            return Err(err);
        }
        ensure!(
            !trailer.contains_key("code") && !trailer.contains_key("message"),
            "Malformed Cursor agent error trailer"
        );
        self.check_pending()
            .context("Cursor agent ended before receiving all native tool results")
    }
}
