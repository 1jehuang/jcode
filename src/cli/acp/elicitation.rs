//! Forwarding of daemon `ask_user` decisions to ACP clients as
//! `elicitation/create` form requests, and the pending-request bookkeeping
//! the forwarded elicitations rely on.

use super::*;

/// Result or error half of a client's JSON-RPC response, keyed by the id we
/// sent in the outbound request.
pub(super) type PendingResponse = Result<Value, (i64, String)>;

/// Outbound JSON-RPC request entry: the owning session and the task waiting
/// for the client's response.
type PendingRequestEntry = (String, oneshot::Sender<PendingResponse>);

pub(super) type PendingRequestMap = Arc<Mutex<HashMap<Value, PendingRequestEntry>>>;

/// The `clientCapabilities.elicitation.form` flag from an `initialize`
/// payload: ACP v1 requires `form` to be present and non-null. ACP v2
/// clients may declare `capabilities.elicitation.form` instead.
pub(super) fn parse_elicitation_form(params: &Value) -> bool {
    let caps = params
        .get("clientCapabilities")
        .or_else(|| params.get("capabilities"));
    caps.and_then(|caps| caps.get("elicitation"))
        .and_then(|elicitation| elicitation.get("form"))
        .is_some_and(|value| !value.is_null())
}

impl JsonRpcMessage {
    /// Test-only construction from request parts, mirroring `parse` for a
    /// request (no top-level result/error).
    #[cfg(test)]
    pub(super) fn from_request_parts(id: Option<Value>, method: &str, params: Value) -> Self {
        Self {
            id,
            method: Some(method.to_string()),
            params,
            result: None,
            error: None,
        }
    }

    /// The response half of this message, if it is a response to a request
    /// we sent: Ok(result) or Err(code, message) from the top-level fields.
    pub(super) fn response(&self) -> Option<PendingResponse> {
        if let Some(error) = &self.error {
            let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
                .to_string();
            return Some(Err((code, message)));
        }
        self.result
            .as_ref()
            .map(|result| Ok(result.clone()))
            .or_else(|| {
                // A response with neither result nor error is malformed, but
                // resolving it as a null result still completes the waiter.
                (self.method.is_none() && self.id.is_some()).then_some(Ok(Value::Null))
            })
    }
}

/// Map a client's elicitation reply onto the daemon's decision choice.
/// `question_0` selects an offered option; `question_0_custom` carries a
/// free-form answer and wins over the listed choice, so a client that
/// fills both rows still delivers its written text; anything else
/// degrades to dismissed so the daemon's ask_user wait always completes.
fn choice_from_elicitation(
    result: &Value,
    options: &[crate::protocol::DecisionOption],
) -> crate::protocol::DecisionChoice {
    let content = result.get("content");
    let custom = content
        .and_then(|content| content.get("question_0_custom"))
        .and_then(Value::as_str)
        .filter(|custom| !custom.is_empty())
        .map(str::to_string);
    if let Some(custom) = custom {
        return crate::protocol::DecisionChoice::Text { text: custom };
    }
    let answer = content
        .and_then(|content| content.get("question_0"))
        .and_then(Value::as_str);
    if let Some(answer) = answer
        && let Some(index) = options.iter().position(|option| option.label == answer)
    {
        return crate::protocol::DecisionChoice::Option {
            index: index as u32 + 1,
        };
    }
    match answer {
        Some(answer) if !answer.is_empty() => crate::protocol::DecisionChoice::Text {
            text: answer.to_string(),
        },
        _ => crate::protocol::DecisionChoice::Dismissed,
    }
}

impl AcpRuntime {
    /// Whether the client advertised `clientCapabilities.elicitation.form`.
    pub(super) fn elicitation_form(&self) -> bool {
        self.elicitation_form.load(Ordering::SeqCst)
    }

    /// Forward a daemon decision to the client as its own task: the event
    /// loop keeps reading daemon events (a decision timeout or turn end must
    /// not wait on the client), and turn teardown cancels the pending
    /// elicitation via `cancel_pending_requests`, which answers the daemon
    /// decision as dismissed so the turn never hangs. The pending entry is
    /// registered here, before the spawn: a cancel that lands between the
    /// DecisionRequest and the spawned task's own registration must find it,
    /// or the task would open a stale form after its turn already ended.
    pub(super) fn spawn_decision_forwarding(
        &self,
        session: Arc<DaemonSession>,
        request_id: String,
        question: String,
        tool_call_id: String,
        options: Vec<crate::protocol::DecisionOption>,
    ) {
        self.register_pending_decision(&session.session_id, &request_id, &tool_call_id);
        let runtime = self.clone();
        tokio::spawn(async move {
            if let Err(err) = runtime
                .handle_decision_request(&session, request_id, question, tool_call_id, options)
                .await
            {
                crate::logging::warn(&format!(
                    "Decision forwarding to the ACP client failed: {err:#}"
                ));
            }
        });
    }

    /// Record that a decision for `tool_call_id` is being forwarded, so a
    /// cancel that arrives before the spawned task opens its elicitation
    /// still retires the request and the task refuses to open a stale form.
    fn register_pending_decision(&self, session_id: &str, request_id: &str, tool_call_id: &str) {
        self.pending_decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(session_id.to_string())
            .or_default()
            .insert(request_id.to_string(), tool_call_id.to_string());
    }

    /// Remove one decision's early registration: the spawned task is about to
    /// open its elicitation, or the decision is already resolved.
    fn unregister_pending_decision(&self, session_id: &str, request_id: &str) {
        let mut pending = self
            .pending_decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(requests) = pending.get_mut(session_id) {
            requests.remove(request_id);
            if requests.is_empty() {
                pending.remove(session_id);
            }
        }
    }

    /// Take the request ids a cancel already retired before their spawned
    /// task opened its elicitation: those tasks must refuse to open a stale
    /// form and answer the daemon dismissed instead.
    pub(super) fn take_cancelled_decisions(&self, session_id: &str) -> Vec<String> {
        self.cancelled_decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id)
            .unwrap_or_default()
    }

    /// Clear one cancelled decision id once its task has answered dismissed.
    fn clear_cancelled_decision(&self, session_id: &str, request_id: &str) {
        let mut cancelled = self
            .cancelled_decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(requests) = cancelled.get_mut(session_id) {
            requests.retain(|cancelled_id| cancelled_id != request_id);
            if requests.is_empty() {
                cancelled.remove(session_id);
            }
        }
    }

    /// Forward an `ask_user` decision as an ACP `elicitation/create` form
    /// request and relay the client's answer back to the daemon. Without the
    /// form capability the decision is answered dismissed right away so the
    /// daemon turn never hangs.
    pub(super) async fn handle_decision_request(
        &self,
        session: &DaemonSession,
        request_id: String,
        question: String,
        tool_call_id: String,
        options: Vec<crate::protocol::DecisionOption>,
    ) -> Result<()> {
        // A cancel landed between the DecisionRequest and this task: never
        // open a stale form for a request the turn already retired.
        if self
            .cancelled_decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&session.session_id)
            .is_some_and(|cancelled| cancelled.contains(&request_id))
        {
            self.clear_cancelled_decision(&session.session_id, &request_id);
            self.send_decision_response(
                session,
                &request_id,
                crate::protocol::DecisionChoice::Dismissed,
            )
            .await?;
            return Ok(());
        }
        self.unregister_pending_decision(&session.session_id, &request_id);
        if !self.elicitation_form() {
            self.send_decision_response(
                session,
                &request_id,
                crate::protocol::DecisionChoice::Dismissed,
            )
            .await?;
            return Ok(());
        }

        // Paired question-tool form: a choice field and a sibling text field
        // whose name starts with the choice name, the pattern clients
        // recognize as their native question card with a free-form row.
        let mut one_of: Vec<Value> = options
            .iter()
            .map(|option| {
                let mut entry = json!({
                    "const": option.label,
                    "title": option.label,
                });
                if let Some(detail) = &option.detail {
                    entry["description"] = json!(detail);
                }
                entry
            })
            .collect();
        // A spec-following client must be able to select a custom answer in
        // `question_0`; the "Other" const is that path, paired with the
        // `question_0_custom` free-form row below.
        one_of.push(json!({
            "const": "Other",
            "title": "Other",
        }));
        let params = json!({
            "sessionId": session.session_id,
            "toolCallId": tool_call_id,
            "mode": "form",
            "message": question,
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "question_0": {
                        "type": "string",
                        "title": question,
                        "oneOf": one_of,
                    },
                    "question_0_custom": {
                        "type": "string",
                        "title": "Other",
                    }
                },
                "required": ["question_0"],
            },
        });
        let response = match self
            .write_request("elicitation/create", params, &session.session_id)
            .await
        {
            Ok(receiver) => receiver,
            Err(err) => {
                crate::logging::warn(&format!(
                    "Failed to send elicitation/create for decision {request_id}: {err:#}"
                ));
                self.send_decision_response(
                    session,
                    &request_id,
                    crate::protocol::DecisionChoice::Dismissed,
                )
                .await?;
                return Ok(());
            }
        };

        let answer = match response.await {
            Ok(Ok(result)) => match result.get("action").and_then(Value::as_str) {
                Some("accept") => choice_from_elicitation(&result, &options),
                Some("decline") => crate::protocol::DecisionChoice::Dismissed,
                // cancel and any other action degrade to dismissed so the
                // daemon's ask_user wait completes either way.
                _ => crate::protocol::DecisionChoice::Dismissed,
            },
            Ok(Err((code, message))) => {
                // E.g. an older client that does not know the method; log and
                // never let the daemon turn hang on the elicitation.
                crate::logging::warn(&format!(
                    "Elicitation for decision {request_id} failed ({code}): {message}"
                ));
                crate::protocol::DecisionChoice::Dismissed
            }
            Err(_) => crate::protocol::DecisionChoice::Dismissed,
        };
        self.send_decision_response(session, &request_id, answer)
            .await?;
        Ok(())
    }

    async fn send_decision_response(
        &self,
        session: &DaemonSession,
        request_id: &str,
        choice: crate::protocol::DecisionChoice,
    ) -> Result<()> {
        let id = session.next_id();
        session
            .send(&Request::DecisionResponse {
                id,
                request_id: request_id.to_string(),
                choice,
            })
            .await
    }

    /// Resolve an incoming client response against an outbound request.
    /// Late answers to cancelled requests are consumed silently (the spec
    /// requires clients to still respond); only ids we never issued stay a
    /// protocol violation the caller reports.
    pub(super) async fn resolve_pending_response(&self, message: &JsonRpcMessage) -> bool {
        let Some(id) = &message.id else {
            return false;
        };
        let Some(response) = message.response() else {
            return false;
        };
        let sender = self.pending_requests.lock().await.remove(id);
        self.tool_pending_request_ids.lock().await.remove(id);
        let Some((_, sender)) = sender else {
            // A late answer to a request we already cancelled: consumed
            // silently, no error to the client. Ids we never issued stay a
            // protocol violation.
            return id
                .as_u64()
                .is_some_and(|id| id < self.next_request_id.load(Ordering::Relaxed));
        };
        if sender.send(response).is_err() {
            // The waiter is gone (turn already torn down); nothing to wake.
            crate::logging::warn("Dropping client response for a discarded elicitation");
        }
        true
    }

    /// Send a JSON-RPC request and register the oneshot that receives its
    /// response. Dropping the receiver cancels the pending entry.
    pub(super) async fn write_request(
        &self,
        method: &str,
        params: Value,
        session_id: &str,
    ) -> Result<oneshot::Receiver<PendingResponse>> {
        let id = Value::from(self.next_request_id.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.pending_requests
            .lock()
            .await
            .insert(id.clone(), (session_id.to_string(), tx));
        if method == "elicitation/create"
            && let Some(tool_call_id) = params.get("toolCallId").and_then(Value::as_str)
        {
            self.tool_pending_request_ids
                .lock()
                .await
                .insert(id.clone(), tool_call_id.to_string());
        }

        self.write_value(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .await?;
        Ok(rx)
    }

    /// Cancel the session's pending outbound requests so each waiter can
    /// answer its daemon decision; used on session/cancel, session/close and
    /// turn teardown so a client that never replies cannot hang the turn.
    /// Each cancellation is announced with `$/cancel_request` so the client
    /// can dismiss its elicitation UI. Decisions registered but not yet
    /// opened are marked cancelled so their spawned task refuses to open a
    /// stale form.
    pub(super) async fn cancel_pending_requests(&self, session_id: &str) {
        const JSONRPC_REQUEST_CANCELLED_BY_TURN: i64 = -32800;
        // Retain other sessions' entries: only the target session's
        // elicitations are cancelled, each to its own waiter.
        let mut cancelled: Vec<(Value, oneshot::Sender<PendingResponse>)> = Vec::new();
        let mut pending = self.pending_requests.lock().await;
        let mut tool_pending_ids = self.tool_pending_request_ids.lock().await;
        pending.retain(|id, (pending_session, sender)| {
            if pending_session == session_id {
                tool_pending_ids.remove(id);
                cancelled.push((id.clone(), std::mem::replace(sender, oneshot::channel().0)));
                false
            } else {
                true
            }
        });
        drop(pending);
        drop(tool_pending_ids);
        // Registrations still waiting for their spawned task: retire them so
        // the task sees the cancel and answers the daemon dismissed.
        let early = self
            .pending_decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id)
            .unwrap_or_default();
        let early: Vec<String> = early.into_keys().collect();
        self.cancelled_decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session_id.to_string(), early);
        for (id, sender) in cancelled {
            if self
                .write_notification("$/cancel_request", json!({"requestId": id}))
                .await
                .is_err()
            {
                crate::logging::warn("Failed to send $/cancel_request to the ACP client");
            }
            if sender
                .send(Err((
                    JSONRPC_REQUEST_CANCELLED_BY_TURN,
                    "cancelled".to_string(),
                )))
                .is_err()
            {
                // The waiter is gone; its turn loop already exited.
                crate::logging::warn("Cancelled elicitation waiter already gone");
            }
        }
    }

    /// Cancel only the elicitations opened for `tool_call_id`. Used when the
    /// matching tool finishes (a decision timeout can answer the daemon
    /// while the form is still open), so an expired question closes instead
    /// of staying open to collect an answer the agent already moved past.
    pub(super) async fn cancel_pending_requests_for_tool(
        &self,
        session_id: &str,
        tool_call_id: &str,
    ) {
        const JSONRPC_REQUEST_CANCELLED_BY_TOOL: i64 = -32800;
        let mut cancelled: Vec<(Value, oneshot::Sender<PendingResponse>)> = Vec::new();
        let mut pending = self.pending_requests.lock().await;
        let mut tool_pending_ids = self.tool_pending_request_ids.lock().await;
        pending.retain(|id, (pending_session, sender)| {
            if pending_session == session_id
                && tool_pending_ids
                    .get(id)
                    .is_some_and(|pending_tool| pending_tool == tool_call_id)
            {
                tool_pending_ids.remove(id);
                cancelled.push((id.clone(), std::mem::replace(sender, oneshot::channel().0)));
                false
            } else {
                true
            }
        });
        drop(pending);
        drop(tool_pending_ids);
        for (_, sender) in cancelled {
            let _ = sender.send(Err((
                JSONRPC_REQUEST_CANCELLED_BY_TOOL,
                "cancelled".to_string(),
            )));
        }
    }
}
