//! Purpose: Send agent-to-client JSON-RPC requests and route the client's responses.
//! Invariants: Each request id resolves once; ask_user always gets an answer or a dismissal.
//! Outbound module/file tree:
//! src/cli/acp/client_requests.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/output.rs
//! ├── external: serde_json [runtime]
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/client_requests.rs
//! ├── src/cli/acp.rs
//! └── src/cli/acp/daemon_events.rs
use super::*;
use crate::protocol::{AskUserAnswer, AskUserQuestion};
use tokio::sync::oneshot;

/// What the client offered in `initialize`, and its pending answers to our requests.
#[derive(Default)]
pub(super) struct ClientRpc {
    pending: std::sync::Mutex<HashMap<String, oneshot::Sender<Value>>>,
    next_id: AtomicU64,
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
            self.next_id.fetch_add(1, Ordering::Relaxed)
        )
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

impl AcpRuntime {
    /// Consumes a client response to one of our requests. Returns false for anything else.
    pub(super) fn route_client_response(&self, line: &str) -> bool {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        if value.get("method").is_some()
            || (value.get("result").is_none() && value.get("error").is_none())
        {
            return false;
        }
        let id = match &value["id"] {
            Value::String(id) => id.clone(),
            other => other.to_string(),
        };
        let waiter = self
            .client
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        if let Some(waiter) = waiter {
            let _ = waiter.send(value);
        }
        true
    }

    pub(super) async fn request_client(&self, method: &str, params: Value) -> Result<Value> {
        let id = format!(
            "jcode-{}",
            self.client.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let (tx, rx) = oneshot::channel();
        let pending = || {
            self.client
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        pending().insert(id.clone(), tx);
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        if let Err(error) = self.write_value(request).await {
            pending().remove(&id);
            return Err(error);
        }
        let response = rx.await.context("ACP client never answered")?;
        if let Some(error) = response.get("error") {
            anyhow::bail!("{method} failed: {error}");
        }
        Ok(response["result"].clone())
    }

    /// Ask the client to show an `ask_user` form, then hand the answers to the daemon.
    /// Runs beside the event reader, which must keep reading while the user answers.
    pub(super) fn answer_ask_user(
        &self,
        session: Arc<DaemonSession>,
        request_id: String,
        tool_call_id: String,
        questions: Vec<AskUserQuestion>,
    ) {
        let runtime = self.clone();
        tokio::spawn(async move {
            let params = ask_user_elicitation(&session.session_id, &tool_call_id, &questions);
            let answers = match runtime.request_client("elicitation/create", params).await {
                Ok(response) => ask_user_answers(&questions, &response),
                Err(error) => {
                    crate::logging::warn(&format!("ACP ask_user elicitation failed: {error:#}"));
                    None
                }
            };
            let id = session.next_id();
            let reply = Request::AskUserResponse {
                id,
                request_id,
                answers,
            };
            if let Err(error) = session.send(&reply).await {
                crate::logging::warn(&format!("ACP ask_user answer not delivered: {error:#}"));
            }
        });
    }
}

/// One form field per question (`q1`..`q4`), in the ACP form-elicitation schema.
pub(super) fn ask_user_elicitation(
    session_id: &str,
    tool_call_id: &str,
    questions: &[AskUserQuestion],
) -> Value {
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
        "toolCallId": tool_call_id,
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
