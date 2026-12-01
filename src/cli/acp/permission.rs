//! Purpose: Ask the ACP client to approve gated tool calls with `session/request_permission`.
//! Invariants: Every daemon approval request gets one answer; cancellation and unknown outcomes reject.
//! Requests go through `client_requests`, which also carries ask_user forms.
use super::*;

pub(super) const ALLOW_ONCE: &str = "allow_once";
pub(super) const ALLOW_ALWAYS: &str = "allow_always";
pub(super) const REJECT_ONCE: &str = "reject_once";

impl AcpRuntime {
    /// Answer the daemon's `tool_approval` by asking the client, unless the
    /// user already allowed this tool for the session. Runs beside the event
    /// reader, so parallel tool calls can wait for answers together.
    pub(super) fn answer_tool_approval(
        &self,
        session: Arc<DaemonSession>,
        request_id: String,
        tool_call_id: String,
        tool_name: String,
        input: Value,
    ) {
        let runtime = self.clone();
        tokio::spawn(async move {
            let always = session
                .always_allowed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&tool_name);
            let allow = always || {
                let params =
                    permission_request(&session.session_id, &tool_call_id, &tool_name, &input);
                let response = runtime
                    .request_client(&session, "session/request_permission", params)
                    .await
                    .unwrap_or_else(|error| {
                        crate::logging::warn(&format!("ACP permission request failed: {error:#}"));
                        None
                    });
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
            let answer = Request::ToolApprovalResponse {
                id: session.next_id(),
                request_id,
                allow,
            };
            runtime.answer_daemon(&session, answer).await;
        });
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

/// The option the user picked from a `session/request_permission` result.
fn selected_option(result: &Value) -> Option<&str> {
    let outcome = result.get("outcome")?;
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
