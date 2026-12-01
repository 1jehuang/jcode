//! Purpose: Send agent-to-client JSON-RPC requests and route the client's responses.
//! Invariants: Each request id resolves once; a cancelled, closed or disconnected request
//! resolves unanswered, so ask_user is dismissed and a permission is rejected.
//! Outbound module/file tree:
//! src/cli/acp/client_requests.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/output.rs
//! ├── external: serde_json [runtime]
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/client_requests.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/daemon_events.rs
//! └── src/cli/acp/permission.rs
use super::*;
use crate::protocol::{AskUserAnswer, AskUserQuestion};
use tokio::sync::oneshot;

/// What the client offered in `initialize`, and its pending answers to our requests.
#[derive(Default)]
pub(super) struct ClientRpc {
    /// Our request id -> (the session it is for, its waiter).
    pending: std::sync::Mutex<HashMap<u64, (String, oneshot::Sender<Value>)>>,
    next_id: AtomicU64,
    /// The client's input closed: nothing can answer any more.
    disconnected: AtomicBool,
    next_compaction: AtomicU64,
    elicitation_form: AtomicBool,
    compaction_updates: AtomicBool,
    /// Session id -> id of the manual compaction still running there.
    compactions: std::sync::Mutex<HashMap<String, String>>,
}

impl ClientRpc {
    pub(super) fn observe_initialize(&self, params: &Value) {
        let caps = &params["clientCapabilities"];
        let offered = |value: &Value| !value.is_null();
        self.elicitation_form
            .store(offered(&caps["elicitation"]["form"]), Ordering::SeqCst);
        self.compaction_updates
            .store(offered(&caps["session"]["compaction"]), Ordering::SeqCst);
    }
    pub(super) fn asks_user(&self) -> bool {
        self.elicitation_form.load(Ordering::SeqCst)
    }
    pub(super) fn takes_compaction_updates(&self) -> bool {
        self.compaction_updates.load(Ordering::SeqCst)
    }
    fn fresh_compaction_id(&self) -> String {
        format!(
            "jcode-compaction-{}",
            self.next_compaction.fetch_add(1, Ordering::Relaxed)
        )
    }
    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<u64, (String, oneshot::Sender<Value>)>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// `session/cancel` or `session/close`: the session's open requests end unanswered.
    pub(super) fn cancel_session(&self, session_id: &str) {
        self.pending()
            .retain(|_, (session, _)| session != session_id);
    }
    /// The client's input closed: every open and later request ends unanswered.
    pub(super) fn disconnect(&self) {
        self.disconnected.store(true, Ordering::SeqCst);
        self.pending().clear();
    }
    fn compactions(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.compactions.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn begin_compaction(&self, session_id: &str) -> String {
        let id = self.fresh_compaction_id();
        self.compactions().insert(session_id.into(), id.clone());
        id
    }
    /// The running manual compaction's id, or a new one for an automatic compaction.
    pub(super) fn finish_compaction(&self, session_id: &str) -> String {
        let running = self.compactions().remove(session_id);
        running.unwrap_or_else(|| self.fresh_compaction_id())
    }
}

/// Forgets a request whose caller stopped waiting.
struct Pending<'a>(&'a ClientRpc, u64);
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0.pending().remove(&self.1);
    }
}

impl AcpRuntime {
    /// Consumes any client response, handing it to the request awaiting it.
    /// A late answer to a request that ended is dropped, never answered back.
    /// Returns false for anything that is not a response.
    pub(super) fn route_client_response(&self, line: &str) -> bool {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        if value.get("method").is_some()
            || (value.get("result").is_none() && value.get("error").is_none())
        {
            return false;
        }
        let waiter = value["id"]
            .as_u64()
            .and_then(|id| self.client.pending().remove(&id));
        if let Some((_, waiter)) = waiter {
            let _ = waiter.send(value);
        }
        true
    }

    /// Send `method` to the client for `session` and await its result. `None`
    /// when it ends unanswered: the client returned an error, the session's
    /// prompt was cancelled or closed, or the client disconnected.
    pub(super) async fn request_client(
        &self,
        session: &DaemonSession,
        method: &str,
        params: Value,
    ) -> Result<Option<Value>> {
        // From 1: some JavaScript clients treat a falsy id 0 as absent.
        let id = self.client.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        self.client
            .pending()
            .insert(id, (session.session_id.clone(), tx));
        let _pending = Pending(&self.client, id);
        // Checked after registering, so a cancel or disconnect racing us still ends it.
        if session.cancel_requested.load(Ordering::SeqCst)
            || self.client.disconnected.load(Ordering::SeqCst)
        {
            return Ok(None);
        }
        self.write_value(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        let Ok(response) = rx.await else {
            return Ok(None);
        };
        if let Some(error) = response.get("error") {
            crate::logging::warn(&format!("ACP {method} failed: {error}"));
            return Ok(None);
        }
        Ok(Some(response["result"].clone()))
    }

    /// Hand the daemon the answer to its request. After a cancel the daemon's
    /// own interrupt ends the waiting call, so nothing is sent.
    pub(super) async fn answer_daemon(&self, session: &DaemonSession, answer: Request) {
        if session.cancel_requested.load(Ordering::SeqCst) {
            return;
        }
        if let Err(error) = session.send(&answer).await {
            crate::logging::warn(&format!(
                "ACP answer not delivered to the daemon: {error:#}"
            ));
        }
    }

    /// Ask the client to show an `ask_user` form, then hand the answers to the daemon.
    /// Runs beside the event reader, which must keep reading while the user answers.
    pub(super) fn answer_ask_user(
        &self,
        session: Arc<DaemonSession>,
        request_id: String,
        questions: Vec<AskUserQuestion>,
    ) {
        let runtime = self.clone();
        tokio::spawn(async move {
            let params = ask_user_elicitation(&session.session_id, &questions);
            let answers = match runtime
                .request_client(&session, "elicitation/create", params)
                .await
            {
                Ok(response) => {
                    response.and_then(|response| ask_user_answers(&questions, &response))
                }
                Err(error) => {
                    crate::logging::warn(&format!("ACP ask_user elicitation failed: {error:#}"));
                    None
                }
            };
            let answer = Request::AskUserResponse {
                id: session.next_id(),
                request_id,
                answers,
            };
            runtime.answer_daemon(&session, answer).await;
        });
    }
}

/// One form field per question (`q1`..`q4`), in the ACP form-elicitation schema.
/// No `toolCallId`: the daemon's id is not the one the client saw on the tool call.
pub(super) fn ask_user_elicitation(session_id: &str, questions: &[AskUserQuestion]) -> Value {
    let properties: serde_json::Map<String, Value> = questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let choices: Vec<Value> = question
                .options
                .iter()
                .map(|o| json!({"const":o.label,"title":o.label,"description":o.description}))
                .collect();
            let field = if question.multi_select {
                json!({"type":"array","title":question.header,"description":question.question,"items":{"anyOf":choices}})
            } else {
                json!({"type":"string","title":question.header,"description":question.question,"oneOf":choices})
            };
            (format!("q{}", index + 1), field)
        })
        .collect();
    let message = questions
        .first()
        .map_or("Jcode has a question", |q| q.question.as_str());
    json!({
        "sessionId": session_id,
        "mode": "form",
        "message": message,
        "requestedSchema": {"type":"object","properties":properties},
        // T3 then takes typed text for a single choice, like ask_user's "Other".
        "_meta": {"cognition.ai/allowOther": true},
    })
}

/// `None` (dismissed) unless the user accepted; unanswered questions get no answers.
pub(super) fn ask_user_answers(
    questions: &[AskUserQuestion],
    response: &Value,
) -> Option<Vec<AskUserAnswer>> {
    if response["action"] != "accept" {
        return None;
    }
    let answers = questions
        .iter()
        .enumerate()
        .map(|(index, question)| AskUserAnswer {
            question: question.question.clone(),
            answers: match &response["content"][format!("q{}", index + 1)] {
                Value::String(answer) => vec![answer.clone()],
                Value::Array(items) => items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect(),
                _ => Vec::new(),
            },
        })
        .collect();
    Some(answers)
}
