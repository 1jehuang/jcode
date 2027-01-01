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

/// Cancel epochs per session, bumped by every `cancel_pending_requests` call.
/// Shares the `pending_requests` mutex so the epoch check in `write_request`
/// and the cancel scan cannot interleave.
#[derive(Default)]
pub(super) struct PendingRequests {
    requests: HashMap<Value, PendingRequestEntry>,
    cancelled_epochs: HashMap<String, u64>,
    next_epoch: u64,
}

impl PendingRequests {
    /// Epoch a new request for `session_id` would register under.
    fn epoch(&self, session_id: &str) -> u64 {
        self.cancelled_epochs.get(session_id).copied().unwrap_or(0)
    }

    /// Mark the session cancelled; later registrations under an older epoch
    /// are refused while a fresh epoch value is handed out.
    fn bump_epoch(&mut self, session_id: &str) -> u64 {
        self.next_epoch += 1;
        let epoch = self.next_epoch;
        self.cancelled_epochs.insert(session_id.to_string(), epoch);
        epoch
    }
}

pub(super) type PendingRequestMap = Arc<Mutex<PendingRequests>>;

/// The `clientCapabilities.elicitation.form` flag from an `initialize`
/// payload: ACP v1 requires `form` to be present and non-null.
pub(super) fn parse_elicitation_form(params: &Value) -> bool {
    let caps = params.get("clientCapabilities");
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
/// Accept picks the matching option, anything else degrades to dismissed so
/// the daemon's ask_user wait always completes.
fn choice_from_elicitation(
    result: &Value,
    options: &[crate::protocol::DecisionOption],
) -> crate::protocol::DecisionChoice {
    let Some(answer) = result
        .get("content")
        .and_then(|content| content.get("answer"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return crate::protocol::DecisionChoice::Dismissed;
    };
    // Rebuild the exact const sequence the schema used: same label-count
    // walk, same taken-set, same suffix loop, so a suffixed answer maps back
    // to the one option whose const it is.
    let mut label_counts: HashMap<&str, usize> = HashMap::new();
    let mut taken_consts: HashSet<String> = HashSet::new();
    let mut consts: Vec<String> = Vec::with_capacity(options.len());
    for option in options {
        let occurrence = label_counts.entry(option.label.as_str()).or_insert(0);
        *occurrence += 1;
        let option_const = unique_option_const(option, *occurrence, &taken_consts);
        taken_consts.insert(option_const.clone());
        consts.push(option_const);
    }
    match consts
        .iter()
        .position(|option_const| *option_const == answer)
    {
        // Schema consts are `label` or a suffixed variant; an accepted
        // answer maps back to the option that const was generated for.
        Some(index) => crate::protocol::DecisionChoice::Option {
            index: index as u32 + 1,
        },
        None => crate::protocol::DecisionChoice::Text { text: answer },
    }
}

/// Schema value for one option: the plain label, or a suffix that no other
/// option's plain label or suffixed label already uses, so each oneOf branch
/// is unique, clients can submit any branch, and answers map back to exactly
/// one option.
fn disambiguated_label(option: &crate::protocol::DecisionOption, occurrence: usize) -> String {
    if occurrence == 1 {
        option.label.clone()
    } else {
        format!("{} ({})", option.label, occurrence)
    }
}

fn unique_option_const(
    option: &crate::protocol::DecisionOption,
    occurrence: usize,
    taken: &HashSet<String>,
) -> String {
    let mut candidate = disambiguated_label(option, occurrence);
    let mut suffix = occurrence;
    while taken.contains(&candidate) {
        suffix += 1;
        candidate = format!("{} ({})", option.label, suffix);
    }
    candidate
}

impl AcpRuntime {
    /// Whether the client advertised `clientCapabilities.elicitation.form`.
    pub(super) fn elicitation_form(&self) -> bool {
        self.elicitation_form.load(Ordering::SeqCst)
    }

    /// Forward a `DecisionRequest` out-of-band. Both event readers use this:
    /// the prompt loop in `run_prompt` and the idle drain between prompts, so a
    /// background task that wakes an attached session still reaches the client
    /// instead of leaving `ask_user` waiting for its timeout.
    ///
    /// Awaiting the form reply inline would stall the calling reader loop. The
    /// epoch read before the spawn lets `cancel_pending_requests` also retire a
    /// spawned waiter that has not registered yet.
    pub(super) async fn spawn_decision_request(
        self,
        session: &Arc<DaemonSession>,
        request_id: String,
        question: String,
        tool_call_id: String,
        options: Vec<crate::protocol::DecisionOption>,
    ) {
        let epoch = self.session_cancel_epoch(&session.session_id).await;
        let decision_session = Arc::clone(session);
        tokio::spawn(async move {
            if let Err(err) = self
                .handle_decision_request(
                    &decision_session,
                    request_id,
                    question,
                    tool_call_id,
                    options,
                    epoch,
                )
                .await
            {
                crate::logging::warn(&format!("Decision forwarding failed: {err:#}"));
            }
        });
    }

    /// Forward an `ask_user` decision as an ACP `elicitation/create` form
    /// request and relay the client's answer back to the daemon. Without the
    /// form capability the decision is answered declined right away so the
    /// daemon turn never hangs.
    pub(super) async fn handle_decision_request(
        &self,
        session: &DaemonSession,
        request_id: String,
        question: String,
        tool_call_id: String,
        options: Vec<crate::protocol::DecisionOption>,
        epoch: u64,
    ) -> Result<()> {
        if !self.elicitation_form() {
            self.send_decision_response(
                session,
                &request_id,
                crate::protocol::DecisionChoice::Dismissed,
            )
            .await?;
            return Ok(());
        }

        // Single flat schema: one required "answer" property whose oneOf
        // entries map to the offered options. Clients translate const/title
        // and description; no x- prefixed keys. Options that share a label
        // get suffixed consts so every branch is unique and submittable.
        let mut label_counts: HashMap<&str, usize> = HashMap::new();
        let mut taken_consts: HashSet<String> = HashSet::new();
        let mut one_of: Vec<Value> = Vec::with_capacity(options.len() + 1);
        for option in &options {
            let occurrence = label_counts.entry(option.label.as_str()).or_insert(0);
            *occurrence += 1;
            let option_const = unique_option_const(option, *occurrence, &taken_consts);
            taken_consts.insert(option_const.clone());
            let mut entry = json!({
                "const": option_const,
                "title": option.label,
            });
            if let Some(detail) = &option.detail {
                entry["description"] = json!(detail);
            }
            one_of.push(entry);
        }
        // DecisionRequest accepts free-form text answers, so the schema keeps
        // one entry matching any string outside the offered labels; exactly
        // one branch matches either way, and an unknown answer maps to the
        // daemon's free-text choice in choice_from_elicitation.
        let offered_labels: Vec<Value> =
            one_of.iter().map(|entry| entry["const"].clone()).collect();
        one_of.push(json!({
            "type": "string",
            "not": {"enum": offered_labels},
            "title": "Other",
        }));
        let params = json!({
            "sessionId": session.session_id,
            "mode": "form",
            "message": question,
            "toolCallId": tool_call_id,
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "answer": {
                        "type": "string",
                        "oneOf": one_of,
                    }
                },
                "required": ["answer"],
            },
        });
        let response = match self
            .write_request_for_epoch("elicitation/create", params, &session.session_id, epoch)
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
        // The daemon answers this request with a bare `Done { id }` that only
        // acknowledges the answer. `read_event` swallows it instead of letting
        // a reader mistake it for a turn end.
        session.idle.decision_ack_ids.lock().await.insert(id);
        let sent = session
            .send(&Request::DecisionResponse {
                id,
                request_id: request_id.to_string(),
                choice,
            })
            .await;
        if sent.is_err() {
            // No acknowledgment can arrive for a request that never went out.
            session.idle.decision_ack_ids.lock().await.remove(&id);
        }
        sent
    }

    /// Resolve an incoming client response against an outbound request. A
    /// missing pending entry is returned as `false` so the caller can reject
    /// the message.
    pub(super) async fn resolve_pending_response(&self, message: &JsonRpcMessage) -> bool {
        let Some(id) = &message.id else {
            return false;
        };
        let Some(response) = message.response() else {
            return false;
        };
        let sender = self.pending_requests.lock().await.requests.remove(id);
        self.tool_pending_request_ids.lock().await.remove(id);
        let Some((_, sender)) = sender else {
            return false;
        };
        if sender.send(response).is_err() {
            // The waiter is gone (turn already torn down); nothing to wake.
            crate::logging::warn("Dropping client response for a discarded elicitation");
        }
        true
    }

    /// Send a JSON-RPC request and register the oneshot that receives its
    /// response. Dropping the receiver cancels the pending entry. A decision
    /// forwarded for `epoch` (captured when its task was spawned) is refused
    /// when the session was cancelled after that spawn, so the question is
    /// answered dismissed instead of appearing after the session or turn
    /// ended. Registration and the epoch check share the pending map's mutex,
    /// closing the race against a concurrent `cancel_pending_requests`.
    pub(super) async fn write_request_for_epoch(
        &self,
        method: &str,
        params: Value,
        session_id: &str,
        epoch: u64,
    ) -> Result<oneshot::Receiver<PendingResponse>> {
        let id = Value::from(self.next_request_id.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending_requests.lock().await;
            if pending.epoch(session_id) != epoch {
                anyhow::bail!("session {session_id} was cancelled before the request was sent");
            }
            pending
                .requests
                .insert(id.clone(), (session_id.to_string(), tx));
        }
        if method == "elicitation/create"
            && let Some(tool_call_id) = params.get("toolCallId").and_then(Value::as_str)
        {
            self.track_tool_pending_request(id.clone(), tool_call_id)
                .await;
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

    /// Register an outbound `elicitation/create` id against the tool call
    /// its decision belongs to, so `cancel_pending_requests_for_tool` can
    /// close exactly the forms that tool opened.
    pub(super) async fn track_tool_pending_request(&self, id: Value, tool_call_id: &str) {
        self.tool_pending_request_ids
            .lock()
            .await
            .insert(id, tool_call_id.to_string());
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
        let mut cancelled: Vec<oneshot::Sender<PendingResponse>> = Vec::new();
        let mut pending = self.pending_requests.lock().await;
        let mut tool_pending_ids = self.tool_pending_request_ids.lock().await;
        pending.requests.retain(|id, (pending_session, sender)| {
            if pending_session == session_id
                && tool_pending_ids
                    .get(id)
                    .is_some_and(|pending_tool| pending_tool == tool_call_id)
            {
                tool_pending_ids.remove(id);
                cancelled.push(std::mem::replace(sender, oneshot::channel().0));
                false
            } else {
                true
            }
        });
        drop(pending);
        drop(tool_pending_ids);
        for sender in cancelled {
            let _ = sender.send(Err((
                JSONRPC_REQUEST_CANCELLED_BY_TOOL,
                "cancelled".to_string(),
            )));
        }
    }

    /// Current cancel epoch for `session_id`; a decision task spawned now
    /// captures this value and is refused if it changes before registration.
    pub(super) async fn session_cancel_epoch(&self, session_id: &str) -> u64 {
        self.pending_requests.lock().await.epoch(session_id)
    }

    /// Cancel the session's pending outbound requests so each waiter can
    /// answer its daemon decision; used on session/cancel and turn teardown
    /// so a client that never replies cannot hang the turn.
    pub(super) async fn cancel_pending_requests(&self, session_id: &str) {
        const JSONRPC_REQUEST_CANCELLED_BY_TURN: i64 = -32800;
        // Bump the session's cancel epoch first: decision tasks spawned before
        // this cancel but not yet registered are refused at registration, so
        // their questions never appear after the session or turn ended.
        // Retain other sessions' entries: only the target session's
        // elicitations are cancelled, each to its own waiter.
        let mut cancelled: Vec<oneshot::Sender<PendingResponse>> = Vec::new();
        let mut pending = self.pending_requests.lock().await;
        pending.bump_epoch(session_id);
        let mut tool_pending_ids = self.tool_pending_request_ids.lock().await;
        pending.requests.retain(|id, (pending_session, sender)| {
            if pending_session == session_id {
                tool_pending_ids.remove(id);
                cancelled.push(std::mem::replace(sender, oneshot::channel().0));
                false
            } else {
                true
            }
        });
        drop(pending);
        drop(tool_pending_ids);
        for sender in cancelled {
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
}
