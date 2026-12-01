//! Purpose: Ask the ACP client to approve gated tool calls with `session/request_permission`.
//! Invariants: Every daemon approval request gets one answer; cancellation and unknown outcomes reject.
use super::*;

pub(super) const ALLOW_ONCE: &str = "allow_once";
pub(super) const ALLOW_ALWAYS: &str = "allow_always";
pub(super) const REJECT_ONCE: &str = "reject_once";

/// JSON-RPC requests this agent sent to the client, awaiting responses.
#[derive(Default)]
pub(super) struct ClientRequests {
    next: AtomicU64,
    pending: std::sync::Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Value>>>,
}

/// Drops a pending request whose waiter stopped waiting.
struct Pending<'a>(&'a ClientRequests, u64);
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.1);
    }
}

impl AcpRuntime {
    /// Hand a client response to the request awaiting it. False when `line`
    /// is not a response to one of ours.
    pub(super) fn complete_client_request(&self, line: &str) -> bool {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        let Some(id) = value.get("id").and_then(Value::as_u64) else {
            return false;
        };
        let waiter = self
            .client_requests
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        waiter.is_some_and(|waiter| {
            let _ = waiter.send(value);
            true
        })
    }

    /// Send a request to the client; `None` when the prompt was cancelled first.
    async fn request_client_permission(
        &self,
        session: &DaemonSession,
        method: &str,
        params: Value,
    ) -> Result<Option<Value>> {
        let requests = &self.client_requests;
        // From 1: some JavaScript clients treat a falsy id 0 as absent.
        let id = requests.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = tokio::sync::oneshot::channel();
        requests
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let _pending = Pending(requests, id);
        let notified = session.cancel_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if session.cancel_requested.load(Ordering::SeqCst) {
            return Ok(None);
        }
        self.write_value(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        tokio::select! {
            response = rx => Ok(response.ok()),
            _ = &mut notified => Ok(None),
        }
    }

    /// Answer the daemon's `tool_approval` by asking the client, unless the
    /// user already allowed this tool for the session.
    pub(super) async fn answer_tool_approval(
        &self,
        session: &DaemonSession,
        request_id: String,
        tool_call_id: String,
        tool_name: String,
        input: Value,
    ) -> Result<()> {
        let always = session
            .always_allowed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&tool_name);
        let allow = always || {
            let params = permission_request(&session.session_id, &tool_call_id, &tool_name, &input);
            let response = self
                .request_client_permission(session, "session/request_permission", params)
                .await?;
            match response.as_ref().and_then(selected_option) {
                Some(ALLOW_ALWAYS) => {
                    session
                        .always_allowed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(tool_name);
                    true
                }
                Some(ALLOW_ONCE) => true,
                _ => false,
            }
        };
        // A cancelled prompt's own Cancel interrupts the waiting call.
        if session.cancel_requested.load(Ordering::SeqCst) {
            return Ok(());
        }
        session
            .send(&Request::ToolApprovalResponse {
                id: session.next_id(),
                request_id,
                allow,
            })
            .await
    }
}

/// Route this session's tool approvals to us. Returns the daemon's planning
/// mode; an older daemon without approvals reports normal mode.
pub(super) async fn enable_tool_approval(session: &DaemonSession) -> bool {
    let id = session.next_id();
    let reply =
        match session
            .send(&Request::SetToolApproval { id, enabled: true })
            .await
        {
            // An older daemon rejects the unknown request with id 0.
            Ok(()) => control::wait(session, id, |event| {
                matches!(event, ServerEvent::ToolApprovalState { id: reply, .. } if *reply == id)
                    || matches!(event, ServerEvent::Error { id: 0, .. })
            })
            .await,
            Err(error) => Err(error),
        };
    match reply {
        Ok(ServerEvent::ToolApprovalState { planning_mode, .. }) => planning_mode,
        other => {
            crate::logging::warn(&format!(
                "ACP: daemon does not route tool approvals: {other:?}"
            ));
            false
        }
    }
}

fn selected_option(response: &Value) -> Option<&str> {
    let outcome = response.get("result")?.get("outcome")?;
    (outcome.get("outcome")?.as_str()? == "selected")
        .then(|| outcome.get("optionId")?.as_str())
        .flatten()
}

pub(super) fn permission_request(
    session_id: &str,
    tool_call_id: &str,
    tool_name: &str,
    input: &Value,
) -> Value {
    // Claude Code's own tools are capitalized (`Bash`, `Edit`).
    let kind = tool_kind(&tool_name.to_ascii_lowercase());
    let locations: Vec<Value> = ["file_path", "path", "notebook_path"]
        .iter()
        .filter_map(|key| input.get(*key)?.as_str())
        .map(|path| json!({"path": path}))
        .collect();
    json!({
        "sessionId": session_id,
        "toolCall": {
            "toolCallId": tool_call_id,
            "title": tool_name,
            "kind": kind,
            "status": "pending",
            "rawInput": input,
            "locations": locations,
        },
        "options": [
            {"optionId": ALLOW_ONCE, "name": "Allow", "kind": ALLOW_ONCE},
            {"optionId": ALLOW_ALWAYS, "name": "Always allow in this session", "kind": ALLOW_ALWAYS},
            {"optionId": REJECT_ONCE, "name": "Reject", "kind": REJECT_ONCE},
        ],
    })
}
