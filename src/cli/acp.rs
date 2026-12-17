use super::dispatch;
use super::provider_init::ProviderChoice;
use crate::protocol::{MemoryStateSnapshot, NotificationType, Request, ServerEvent};
use crate::transport::{ReadHalf, WriteHalf};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc, oneshot};

mod elicitation;
use elicitation::{PendingRequestMap, parse_elicitation_form};

const ACP_PROTOCOL_VERSION: u64 = 1;

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_INTERNAL_ERROR: i64 = -32603;
const JSONRPC_SERVER_ERROR: i64 = -32000;
const JSONRPC_REQUEST_CANCELLED: i64 = -32800;
const JSONRPC_RESOURCE_NOT_FOUND: i64 = -32002;

/// The daemon attached a different session than the one a load/resume
/// requested. It silently starts a fresh session for an id it does not
/// know (desktop panels rely on that), so a mismatch is the only signal
/// that the requested conversation does not exist.
#[derive(Debug)]
struct WrongSessionAttached {
    attached_id: String,
    target_id: String,
}

impl std::fmt::Display for WrongSessionAttached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Attached '{}', expected '{}'",
            self.attached_id, self.target_id
        )
    }
}

impl std::error::Error for WrongSessionAttached {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AcpProfile {
    Standard,
    Extended,
    Full,
}

impl AcpProfile {
    fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "extended" => Self::Extended,
            "full" => Self::Full,
            _ => Self::Standard,
        }
    }

    fn is_extended(self) -> bool {
        matches!(self, Self::Extended | Self::Full)
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Extended => "extended",
            Self::Full => "full",
        }
    }
}

#[derive(Debug)]
struct JsonRpcMessage {
    id: Option<Value>,
    method: Option<String>,
    params: Value,
    /// Top-level `result` of a client's response to a request we sent.
    result: Option<Value>,
    /// Top-level `error` of a client's response, kept whole so the code
    /// and message both reach the pending-request waiter.
    error: Option<Value>,
}

impl JsonRpcMessage {
    fn parse(line: &str) -> std::result::Result<Self, (i64, String)> {
        let value: Value =
            serde_json::from_str(line).map_err(|err| (JSONRPC_PARSE_ERROR, err.to_string()))?;
        let object = value.as_object().ok_or_else(|| {
            (
                JSONRPC_INVALID_REQUEST,
                "JSON-RPC message must be an object".to_string(),
            )
        })?;
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err((
                JSONRPC_INVALID_REQUEST,
                "JSON-RPC message must include jsonrpc=\"2.0\"".to_string(),
            ));
        }
        Ok(Self {
            id: object.get("id").cloned(),
            method: object
                .get("method")
                .and_then(Value::as_str)
                .map(str::to_string),
            params: object.get("params").cloned().unwrap_or(Value::Null),
            result: object.get("result").cloned(),
            error: object.get("error").cloned(),
        })
    }
}

mod session;

use session::{
    DaemonSession, POKE_QUEUE_CAP, cleanup_prompt_state, is_daemon_disconnect, read_stdin_lines,
    wait_for_effort_changed, wait_for_model_changed,
};

impl DaemonSession {
    /// Effective skills for this session: global skills plus the workspace's
    /// project-local overlay, loaded fresh so newly installed skills resolve.
    fn skills(&self) -> crate::skill::SkillRegistry {
        crate::skill::SkillRegistry::load_for_working_dir(self.working_dir.as_deref())
            .unwrap_or_default()
    }
}

/// Client capabilities from `initialize`, captured once and shared with every
/// session mapper.
#[derive(Clone, Debug, Default)]
struct ClientCapabilities {
    notices: bool,
    subagents: bool,
    compaction: bool,
    plan: bool,
}

impl ClientCapabilities {
    fn from_params(params: &Value) -> Self {
        let caps = params.get("clientCapabilities");
        let session = caps.and_then(|caps| caps.get("session"));
        Self {
            notices: session
                .and_then(|session| session.get("notices"))
                .is_some_and(|value| value.is_object()),
            compaction: session
                .and_then(|session| session.get("compaction"))
                .is_some_and(|value| value.is_object()),
            subagents: caps
                .and_then(|caps| caps.get("subagents"))
                .is_some_and(|value| value.is_object()),
            plan: caps
                .and_then(|caps| caps.get("plan"))
                .is_some_and(|value| value.is_object()),
        }
    }
}

/// Session-scoped provider/model state used to surface ACP `configOptions`
/// (model selector, reasoning effort) and `usage_update` notifications.
#[derive(Clone, Debug, Default)]
struct SessionUiState {
    provider_name: Option<String>,
    model: Option<String>,
    available_models: Vec<String>,
    reasoning_effort: Option<String>,
}

#[derive(Debug, Default)]
struct TurnUsage {
    reported: bool,
    input_tokens: u64,
    output_tokens: u64,
    cached_read_tokens: Option<u64>,
    cached_write_tokens: Option<u64>,
    call_snapshot: (u64, u64, Option<u64>, Option<u64>),
}

impl TurnUsage {
    fn begin_call(&mut self) {
        self.call_snapshot = (0, 0, None, None);
    }

    fn observe_snapshot(
        &mut self,
        input: u64,
        output: u64,
        cache_read: Option<u64>,
        cache_write: Option<u64>,
    ) {
        let previous = self.call_snapshot;
        self.add(
            input.saturating_sub(previous.0),
            output.saturating_sub(previous.1),
            cache_read.map(|value| value.saturating_sub(previous.2.unwrap_or(0))),
            cache_write.map(|value| value.saturating_sub(previous.3.unwrap_or(0))),
        );
        self.call_snapshot = (
            input.max(previous.0),
            output.max(previous.1),
            cache_read
                .map(|value| value.max(previous.2.unwrap_or(0)))
                .or(previous.2),
            cache_write
                .map(|value| value.max(previous.3.unwrap_or(0)))
                .or(previous.3),
        );
    }
    fn add(
        &mut self,
        input_tokens: u64,
        output_tokens: u64,
        cached_read_tokens: Option<u64>,
        cached_write_tokens: Option<u64>,
    ) {
        self.reported = true;
        self.input_tokens = self.input_tokens.saturating_add(input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(output_tokens);
        add_optional_tokens(&mut self.cached_read_tokens, cached_read_tokens);
        add_optional_tokens(&mut self.cached_write_tokens, cached_write_tokens);
    }

    fn to_acp(&self) -> Option<Value> {
        if !self.reported {
            return None;
        }

        let total_tokens = self
            .input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cached_read_tokens.unwrap_or(0))
            .saturating_add(self.cached_write_tokens.unwrap_or(0));
        let mut usage = json!({
            "totalTokens": total_tokens,
            "inputTokens": self.input_tokens,
            "outputTokens": self.output_tokens,
        });
        let object = usage.as_object_mut().expect("usage is an object");
        if let Some(tokens) = self.cached_read_tokens {
            object.insert("cachedReadTokens".to_string(), json!(tokens));
        }
        if let Some(tokens) = self.cached_write_tokens {
            object.insert("cachedWriteTokens".to_string(), json!(tokens));
        }
        Some(usage)
    }
}

fn add_optional_tokens(total: &mut Option<u64>, tokens: Option<u64>) {
    if let Some(tokens) = tokens {
        *total = Some(total.unwrap_or(0).saturating_add(tokens));
    }
}

/// Tracks daemon events for one ACP prompt and derives its ACP stop reason.
///
/// Only the terminal outcome of the whole turn counts: a limit or refusal
/// followed by another model request (a successful continuation) is reset.
#[derive(Debug, Default)]
struct TurnOutcome {
    acked: bool,
    interrupted: bool,
    terminal: Option<&'static str>,
}

impl TurnOutcome {
    fn observe(&mut self, event: &ServerEvent, prompt_id: u64) {
        match event {
            ServerEvent::Ack { id } if *id == prompt_id => self.acked = true,
            // Interrupts read before our prompt was acknowledged are stale
            // leftovers from an earlier turn, not this prompt's outcome.
            ServerEvent::Interrupted if self.acked => self.interrupted = true,
            ServerEvent::KvCacheRequest { .. } | ServerEvent::RetryRollback { .. } => {
                self.terminal = None;
            }
            ServerEvent::TurnStopped {
                reason,
                message,
                provider_stop_reason,
            } => match reason {
                crate::protocol::TurnStopReason::LimitReached => {
                    let raw = provider_stop_reason.as_deref().unwrap_or_default();
                    let lower = message.to_ascii_lowercase();
                    self.terminal = Some(
                        if raw.contains("turn_requests")
                            || lower.contains("request limit")
                            || lower.contains("max turn")
                        {
                            "max_turn_requests"
                        } else {
                            "max_tokens"
                        },
                    );
                }
                crate::protocol::TurnStopReason::ProviderGuardrail => {
                    self.terminal = Some("refusal");
                }
                crate::protocol::TurnStopReason::Interrupted if self.acked => {
                    self.interrupted = true;
                }
                _ => {}
            },
            ServerEvent::ProviderGuardrail { stop_reason, .. } => {
                if stop_reason.as_deref().is_some_and(is_refusal_stop_reason) {
                    self.terminal = Some("refusal");
                }
            }
            _ => {}
        }
    }

    fn stop_reason(&self, cancel_requested: bool) -> &'static str {
        if cancel_requested || self.interrupted {
            "cancelled"
        } else {
            self.terminal.unwrap_or("end_turn")
        }
    }
}

fn is_refusal_stop_reason(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    [
        "refusal",
        "content_filter",
        "safety",
        "blocked",
        "prohibited",
        "guardrail",
    ]
    .iter()
    .any(|needle| reason.contains(needle))
}

fn prompt_response(stop_reason: &str, usage: &TurnUsage) -> Value {
    let mut response = json!({ "stopReason": stop_reason });
    if let Some(usage) = usage.to_acp()
        && let Some(object) = response.as_object_mut()
    {
        // The response root is reserved for future ACP versions, so the usage
        // breakdown travels under the extension _meta key instead.
        object.insert("_meta".to_string(), json!({ "com.jcode/usage": usage }));
    }
    response
}

impl SessionUiState {
    fn from_history_fields(
        provider_name: Option<String>,
        provider_model: Option<String>,
        available_models: Vec<String>,
        reasoning_effort: Option<String>,
    ) -> Self {
        Self {
            provider_name,
            model: provider_model,
            available_models,
            reasoning_effort,
        }
    }

    fn context_limit(&self) -> u64 {
        self.model
            .as_deref()
            .and_then(|model| {
                crate::provider::context_limit_for_model_with_provider(
                    model,
                    self.provider_name.as_deref(),
                )
            })
            .unwrap_or(crate::provider::DEFAULT_CONTEXT_LIMIT) as u64
    }
}

#[derive(Clone)]
struct AcpRuntime {
    stdout: Arc<Mutex<Box<dyn tokio::io::AsyncWrite + Send + Unpin>>>,
    sessions: Arc<Mutex<HashMap<String, Arc<DaemonSession>>>>,
    profile: AcpProfile,
    provider_choice: ProviderChoice,
    model: Option<String>,
    provider_profile: Option<String>,
    /// Whether the client's `initialize` request advertised
    /// `clientCapabilities.subagents`, gating `subagent_update` output.
    subagents_supported: Arc<AtomicBool>,
    /// Whether the client's `initialize` advertised
    /// `clientCapabilities.session.notices`, gating notice forwarding.
    notices_enabled: Arc<AtomicBool>,
    /// Whether the client advertised `clientCapabilities.session.compaction`,
    /// gating `compaction_update` / `compaction_summary_chunk` output.
    compaction_supported: Arc<AtomicBool>,
    /// Whether the client advertised the unstable `clientCapabilities.plan`
    /// capability, switching todo snapshots to `plan_update` output.
    plan_supported: Arc<AtomicBool>,
    /// Whether a valid `initialize` request has been processed. The spec
    /// requires rejecting every other request before initialization with
    /// JSON-RPC invalid request (-32600).
    initialized: Arc<AtomicBool>,
    /// Dial this socket instead of the shared daemon, without spawning one.
    /// Lets tests stand in a daemon that restarts.
    socket_override: Option<PathBuf>,
    /// Whether the client advertised `clientCapabilities.elicitation.form`,
    /// gating `elicitation/create` forwarding of daemon decisions.
    elicitation_form: Arc<AtomicBool>,
    /// Outbound request ids -> waiters; entries live only while expected.
    pending_requests: PendingRequestMap,
    next_request_id: Arc<AtomicU64>,
}

impl AcpRuntime {
    fn new(
        profile: AcpProfile,
        provider_choice: ProviderChoice,
        model: Option<String>,
        provider_profile: Option<String>,
    ) -> Self {
        Self {
            stdout: Arc::new(Mutex::new(
                Box::new(tokio::io::stdout()) as Box<dyn tokio::io::AsyncWrite + Send + Unpin>
            )),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            profile,
            provider_choice,
            model,
            provider_profile,
            subagents_supported: Arc::new(AtomicBool::new(false)),
            notices_enabled: Arc::new(AtomicBool::new(false)),
            compaction_supported: Arc::new(AtomicBool::new(false)),
            plan_supported: Arc::new(AtomicBool::new(false)),
            initialized: Arc::new(AtomicBool::new(false)),
            socket_override: None,
            elicitation_form: Arc::new(AtomicBool::new(false)),
            pending_requests: Arc::new(Mutex::new(elicitation::PendingRequests::default())),
            next_request_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Whether the client advertised the ACP `subagents` capability.
    fn subagents_supported(&self) -> bool {
        self.subagents_supported.load(Ordering::SeqCst)
    }

    /// Whether the client advertised the ACP `session.compaction` capability.
    fn compaction_supported(&self) -> bool {
        self.compaction_supported.load(Ordering::SeqCst)
    }

    /// Whether the client advertised the unstable ACP `plan` capability.
    fn plan_supported(&self) -> bool {
        self.plan_supported.load(Ordering::SeqCst)
    }

    async fn run(self) -> Result<()> {
        let stdin = BufReader::new(tokio::io::stdin());
        let (stdin_tx, mut stdin_rx) = mpsc::channel::<Result<String, String>>(64);
        tokio::spawn(read_stdin_lines(stdin, stdin_tx));
        // Session-scoped daemon events (todos, swarm snapshots, renames) keep
        // streaming between prompts; without a periodic drain the daemon's
        // per-client queue accumulates for as long as the client stays idle.
        let mut idle_drain = tokio::time::interval(Duration::from_millis(500));

        loop {
            let line = tokio::select! {
                line = stdin_rx.recv() => match line {
                    None => return Ok(()),
                    Some(Ok(line)) => line,
                    Some(Err(err)) => anyhow::bail!(err),
                },
                _ = idle_drain.tick() => {
                    self.drain_idle_sessions().await?;
                    continue;
                }
            };
            if line.trim().is_empty() {
                continue;
            }

            let message = match JsonRpcMessage::parse(&line) {
                Ok(message) => message,
                Err((code, message)) => {
                    self.write_error_value(
                        Value::Null,
                        code,
                        format!("Invalid JSON-RPC request: {message}"),
                    )
                    .await?;
                    continue;
                }
            };

            self.handle_message(message).await?;
        }
    }

    async fn handle_message(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(method) = message.method.as_deref() else {
            if let Some(id) = &message.id
                && !self.resolve_pending_response(&message).await
            {
                self.write_error_value(
                    id.clone(),
                    JSONRPC_INVALID_REQUEST,
                    "JSON-RPC request missing method".to_string(),
                )
                .await?;
            }
            return Ok(());
        };

        match method {
            "initialize" => {
                let capabilities = ClientCapabilities::from_params(&message.params);
                self.subagents_supported
                    .store(capabilities.subagents, Ordering::SeqCst);
                self.compaction_supported
                    .store(capabilities.compaction, Ordering::SeqCst);
                self.notices_enabled
                    .store(capabilities.notices, Ordering::Relaxed);
                self.plan_supported
                    .store(capabilities.plan, Ordering::SeqCst);
                self.elicitation_form
                    .store(parse_elicitation_form(&message.params), Ordering::SeqCst);
                if let Some(id) = message.id {
                    self.write_result(id, initialize_result(&message.params, self.profile))
                        .await?;
                    self.initialized.store(true, Ordering::SeqCst);
                }
            }
            "$/cancel_request" => {
                self.handle_cancel_request(message).await?;
            }
            _ if !self.initialized.load(Ordering::SeqCst) => {
                // Every request before a successful initialize is invalid per
                // the ACP spec, regardless of the method.
                if let Some(id) = message.id {
                    self.write_error_value(
                        id,
                        JSONRPC_INVALID_REQUEST,
                        "Agent is not initialized; send initialize first".to_string(),
                    )
                    .await?;
                }
            }
            "session/new" => self.handle_session_new(message).await?,
            "session/list" => self.handle_session_list(message).await?,
            "session/load" => self.handle_session_load(message, true).await?,
            "session/resume" => self.handle_session_load(message, false).await?,
            "session/prompt" => self.handle_session_prompt(message).await?,
            "session/cancel" => self.handle_session_cancel(message).await?,
            "session/close" => self.handle_session_close(message).await?,
            "session/fork" => self.handle_session_fork(message).await?,
            "session/set_config_option" => self.handle_set_config_option(message).await?,
            "session/set_model" => {
                self.handle_compat_config_option(
                    message,
                    CONFIG_ID_MODEL,
                    &["modelId", "model"],
                    "session/set_model",
                )
                .await?
            }
            "session/set_reasoning_effort" => {
                self.handle_compat_config_option(
                    message,
                    CONFIG_ID_EFFORT,
                    &["effort", "reasoningEffort"],
                    "session/set_reasoning_effort",
                )
                .await?
            }
            _ if method.starts_with('_') => {
                if let Some(id) = message.id {
                    self.write_error_value(
                        id,
                        JSONRPC_METHOD_NOT_FOUND,
                        format!("Unsupported Jcode ACP extension method: {method}"),
                    )
                    .await?;
                }
            }
            _ => {
                if let Some(id) = message.id {
                    self.write_error_value(
                        id,
                        JSONRPC_METHOD_NOT_FOUND,
                        format!("Unsupported ACP method: {method}"),
                    )
                    .await?;
                }
            }
        }

        Ok(())
    }

    async fn handle_session_new(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        let cwd = match required_cwd_from_params(&message.params) {
            Ok(cwd) => cwd,
            Err(err) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                    .await?;
                return Ok(());
            }
        };
        if let Err(err) = validate_acp_mcp_servers(&message.params) {
            self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                .await?;
            return Ok(());
        }

        match self.create_new_session(cwd).await {
            Ok(session) => {
                let session_id = session.session_id.clone();
                let state = session.ui_state.lock().await.clone();
                self.sessions
                    .lock()
                    .await
                    .insert(session_id.clone(), Arc::new(session));
                let mut result = json!({ "sessionId": session_id });
                insert_session_configuration(&mut result, &state);
                self.write_result(id, result).await?;
                self.write_available_commands(&session_id).await?;
            }
            Err(err) => {
                self.write_error_value(
                    id,
                    JSONRPC_INTERNAL_ERROR,
                    format!("Failed to create Jcode session: {err:#}"),
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn handle_session_list(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        match session_list::session_list_result(&message.params) {
            Ok(result) => self.write_result(id, result).await?,
            Err(err) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, format!("{err:#}"))
                    .await?;
            }
        }
        Ok(())
    }

    async fn handle_session_load(
        &self,
        message: JsonRpcMessage,
        replay_history: bool,
    ) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        let session_id = match required_session_id(&message.params) {
            Ok(session_id) => session_id,
            Err(err) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                    .await?;
                return Ok(());
            }
        };
        // Loading a child session the parent announced would attach its
        // transcript outside the parent turn; the spec routes child access
        // through the parent, so reject the id like close does.
        if self.sessions.lock().await.values().any(|session| {
            session
                .mapper
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .has_announced_subagent(&session_id)
        }) {
            self.write_error_value(
                id,
                JSONRPC_INVALID_PARAMS,
                format!("Cannot load an announced subagent session: {session_id}"),
            )
            .await?;
            return Ok(());
        }
        let cwd = match required_cwd_from_params(&message.params) {
            Ok(cwd) => cwd,
            Err(err) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                    .await?;
                return Ok(());
            }
        };
        if let Err(err) = validate_acp_mcp_servers(&message.params) {
            self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                .await?;
            return Ok(());
        }
        // The daemon's target-aware subscribe is authoritative: it rejects a
        // truly unknown id itself, while accepting live sessions another
        // client created that have no snapshot on disk yet. No adapter-side
        // pre-check here (it would break attaching those live sessions);
        // attach_existing_session_connected instead bails when the daemon
        // attaches a different id than requested.
        match self
            .attach_existing_session(session_id.clone(), cwd, replay_history)
            .await
        {
            Ok(session) => {
                let state = session.ui_state.lock().await.clone();
                self.sessions
                    .lock()
                    .await
                    .insert(session.session_id.clone(), Arc::new(session));
                let mut result = json!({});
                insert_session_configuration(&mut result, &state);
                self.write_result(id, result).await?;
                self.write_available_commands(&session_id).await?;
            }
            Err(err) => {
                // A wrong-id attach means the daemon did not know the
                // requested session: report the spec's session-not-found
                // shape (-32002 + data.sessionId) so hosts can tell a
                // deleted conversation apart from a server failure.
                if err.downcast_ref::<WrongSessionAttached>().is_some() {
                    self.write_unknown_session_error(id, &session_id).await?;
                    return Ok(());
                }
                self.write_error_value(
                    id,
                    JSONRPC_INTERNAL_ERROR,
                    format!("Failed to attach Jcode session '{session_id}': {err:#}"),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// `$/cancel_request`: optional JSON-RPC cancellation. jcode has no
    /// mid-flight method worth aborting (prompts are cancelled via
    /// `session/cancel`), so respond with the reserved Request cancelled
    /// error, which the spec allows when the receiver does not abort.
    async fn handle_cancel_request(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        self.write_error_value(
            id,
            JSONRPC_REQUEST_CANCELLED,
            "Request cancelled".to_string(),
        )
        .await
    }

    /// -32002 error with `data.sessionId`, the spec shape for a referenced
    /// session that does not exist.
    async fn write_unknown_session_error(&self, id: Value, session_id: &str) -> Result<()> {
        self.write_value(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": JSONRPC_RESOURCE_NOT_FOUND,
                "message": format!("Session not found: {session_id}"),
                "data": { "sessionId": session_id },
            }
        }))
        .await
    }

    async fn enqueue_poke_control(
        &self,
        session: &DaemonSession,
        id: Value,
        arg: Option<String>,
    ) -> Result<bool> {
        let mut queue = session.queued_poke_commands.lock().await;
        if !session.prompt_running.load(Ordering::SeqCst) {
            return Ok(false);
        }
        if let Some(position) = queue.iter().position(|(_, queued)| *queued == arg) {
            if let Some((old_id, _)) = queue.remove(position) {
                queue.push_back((id, arg));
                drop(queue);
                self.write_error_value(
                    old_id,
                    JSONRPC_SERVER_ERROR,
                    "poke superseded by a newer queued poke".to_string(),
                )
                .await?;
            }
        } else if queue.len() >= POKE_QUEUE_CAP {
            drop(queue);
            self.write_error_value(id, JSONRPC_SERVER_ERROR, "poke queue full".to_string())
                .await?;
        } else {
            queue.push_back((id, arg));
        }
        Ok(true)
    }

    async fn handle_session_prompt(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        let session_id = match required_session_id(&message.params) {
            Ok(session_id) => session_id,
            Err(err) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                    .await?;
                return Ok(());
            }
        };
        let explicit_skill = explicit_skill_from_params(&message.params);
        let (text, images) = match prompt_from_params(&message.params) {
            Ok(prompt) => prompt,
            Err(err) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                    .await?;
                return Ok(());
            }
        };
        let session = {
            let sessions = self.sessions.lock().await;
            sessions.get(&session_id).cloned()
        };
        let Some(session) = session else {
            self.write_unknown_session_error(id, &session_id).await?;
            return Ok(());
        };

        if let Some(Ok(AcpSlashCommand::Poke(arg))) = parse_acp_slash_command(&text)
            && self.enqueue_poke_control(&session, id.clone(), arg).await?
        {
            return Ok(());
        }

        if session
            .prompt_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            self.write_error_value(
                id,
                JSONRPC_SERVER_ERROR,
                format!("Session {session_id} is already processing a prompt"),
            )
            .await?;
            return Ok(());
        }

        let runtime = self.clone();
        tokio::spawn(async move {
            let result = runtime
                .run_prompt(id.clone(), session, text, images, explicit_skill)
                .await;
            if let Err(err) = result
                && let Err(error) = runtime
                    .write_error_value(
                        id,
                        JSONRPC_INTERNAL_ERROR,
                        format!("Prompt failed: {err:#}"),
                    )
                    .await
            {
                crate::logging::warn(&format!("Failed to report ACP prompt error: {error:#}"));
            }
        });
        Ok(())
    }

    async fn handle_session_cancel(&self, message: JsonRpcMessage) -> Result<()> {
        let session_id = match required_session_id(&message.params) {
            Ok(session_id) => session_id,
            Err(err) => {
                if let Some(id) = message.id {
                    self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                        .await?;
                }
                return Ok(());
            }
        };
        let session = {
            let sessions = self.sessions.lock().await;
            sessions.get(&session_id).cloned()
        };
        if let Some(session) = session {
            // Only forward a cancel when an ACP prompt is in flight; an idle
            // daemon cancel can emit a stray interrupt the next prompt would
            // misattribute to itself.
            if session.prompt_running.load(Ordering::SeqCst) {
                self.cancel_pending_requests(&session.session_id).await;
                let _ = session.cancel_prompt().await;
            }
        } else {
            // A cancel for a session this client never created can only be a
            // announced child: the announcement advertised `cancel`, and the
            // daemon's comm_stop is the stop path for spawned workers. The
            // parent's connection carries the coordinator authority.
            let parent = {
                let sessions = self.sessions.lock().await;
                sessions
                    .values()
                    .find(|session| {
                        session
                            .mapper
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .has_announced_subagent(&session_id)
                    })
                    .cloned()
            };
            if let Some(parent) = parent {
                let stop_id = parent.next_id();
                if let Err(error) = parent
                    .send(&Request::CommStop {
                        id: stop_id,
                        session_id: parent.session_id.clone(),
                        target_session: session_id.clone(),
                        force: None,
                    })
                    .await
                {
                    crate::logging::warn(&format!(
                        "Failed to forward session/cancel for child {session_id}: {error:#}"
                    ));
                }
            }
        }
        if let Some(id) = message.id {
            self.write_result(id, json!({})).await?;
        }
        Ok(())
    }

    async fn handle_session_close(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        let session_id = match required_session_id(&message.params) {
            Ok(session_id) => session_id,
            Err(err) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                    .await?;
                return Ok(());
            }
        };
        // ACP-LIST/SUBAGENT: announced child sessions are addressed only
        // through their parent; direct close of a child is invalid params.
        if self.sessions.lock().await.values().any(|session| {
            session
                .mapper
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .has_announced_subagent(&session_id)
        }) {
            self.write_error_value(
                id,
                JSONRPC_INVALID_PARAMS,
                format!("Cannot close an announced subagent session: {session_id}"),
            )
            .await?;
            return Ok(());
        }
        if let Some(session) = self.sessions.lock().await.remove(&session_id) {
            self.cancel_pending_requests(&session_id).await;
            let cancel_id = session.next_id();
            let _ = session.send(&Request::Cancel { id: cancel_id }).await;
        }
        self.write_result(id, json!({})).await?;
        Ok(())
    }

    async fn handle_session_fork(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        let session_id = match required_session_id(&message.params) {
            Ok(session_id) => session_id,
            Err(err) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                    .await?;
                return Ok(());
            }
        };
        if let Err(err) = validate_session_fork_params(&message.params) {
            self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                .await?;
            return Ok(());
        }
        // The persisted snapshot is authoritative: a chat may still be writing its
        // current turn, and a fork must copy a saved conversation, never half of one.
        let working_dir = match optional_absolute_cwd(&message.params) {
            Ok(cwd) => cwd.map(|cwd| cwd.to_string_lossy().into_owned()),
            Err(err) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                    .await?;
                return Ok(());
            }
        };
        let forked = tokio::task::spawn_blocking(move || {
            let (child_id, _name) =
                crate::server::fork_session(&session_id, working_dir.as_deref())?;
            // ACP forks are active on the requesting connection, so the attach below
            // needs the copy's saved directory when the client omitted `cwd`.
            let cwd = crate::session::Session::load(&child_id)?.working_dir;
            anyhow::Ok((child_id, cwd))
        })
        .await
        .map_err(|err| err.to_string())
        .and_then(|result| result.map_err(|err| format!("{err:#}")));
        match forked {
            Ok((child_id, child_cwd)) => {
                let cwd = child_cwd.map(PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                });
                match self
                    .attach_existing_session(child_id.clone(), cwd, false)
                    .await
                {
                    Ok(session) => {
                        // A fork must stay addressable by the returned id; a
                        // different session would resume a conversation that
                        // never reached disk.
                        if session.session_id != child_id {
                            self.write_error_value(
                                id,
                                JSONRPC_INTERNAL_ERROR,
                                format!(
                                    "Fork attached as '{}', expected '{child_id}'",
                                    session.session_id
                                ),
                            )
                            .await?;
                            return Ok(());
                        }
                        let state = session.ui_state.lock().await.clone();
                        self.sessions
                            .lock()
                            .await
                            .insert(child_id.clone(), Arc::new(session));
                        let mut result = json!({ "sessionId": child_id });
                        insert_session_configuration(&mut result, &state);
                        self.write_result(id, result).await?;
                        self.write_available_commands(&child_id).await?;
                    }
                    Err(err) => {
                        self.write_error_value(
                            id,
                            JSONRPC_INTERNAL_ERROR,
                            format!("Could not activate forked session '{child_id}': {err:#}"),
                        )
                        .await?;
                    }
                }
            }
            Err(err) => {
                self.write_error_value(
                    id,
                    JSONRPC_INTERNAL_ERROR,
                    format!("Could not fork session: {err}"),
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn handle_set_config_option(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        let session_id = match required_session_id(&message.params) {
            Ok(session_id) => session_id,
            Err(err) => {
                self.write_error_value(id, JSONRPC_INVALID_PARAMS, err)
                    .await?;
                return Ok(());
            }
        };
        let config_id = message
            .params
            .get("configId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let value = message
            .params
            .get("value")
            .and_then(Value::as_str)
            .map(str::to_string);
        let (Some(config_id), Some(value)) = (config_id, value) else {
            self.write_error_value(
                id,
                JSONRPC_INVALID_PARAMS,
                "session/set_config_option requires string configId and value".to_string(),
            )
            .await?;
            return Ok(());
        };

        let session = {
            let sessions = self.sessions.lock().await;
            sessions.get(&session_id).cloned()
        };
        let Some(session) = session else {
            self.write_unknown_session_error(id, &session_id).await?;
            return Ok(());
        };
        if session.prompt_running.load(Ordering::SeqCst) {
            self.write_error_value(
                id,
                JSONRPC_SERVER_ERROR,
                format!("Session {session_id} is processing a prompt; retry when it finishes"),
            )
            .await?;
            return Ok(());
        }

        // Select options are the values this agent advertised for the option;
        // anything else is an invalid parameter, not a daemon failure. Some
        // providers would otherwise accept arbitrary model ids and report a
        // bogus currentValue for a value the client never saw as valid.
        {
            let state = session.ui_state.lock().await;
            let options = session_config_options(&state);
            let Some(option) = options.iter().find(|option| {
                option.get("id").and_then(Value::as_str) == Some(config_id.as_str())
            }) else {
                self.write_error_value(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    format!("Unknown config option id: {config_id}"),
                )
                .await?;
                return Ok(());
            };
            let supported = option
                .get("options")
                .and_then(Value::as_array)
                .map(|entries| {
                    entries.iter().any(|entry| {
                        entry.get("value").and_then(Value::as_str) == Some(value.as_str())
                    })
                })
                .unwrap_or(false);
            if !supported {
                self.write_error_value(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    format!("Unsupported value for {config_id}: {value}"),
                )
                .await?;
                return Ok(());
            }
        }

        // Model and effort changes are idempotent, so a dead connection is
        // reattached and retried; failures become a JSON-RPC error instead of
        // ending the ACP process.
        let apply_result = self
            .with_reconnect(&session, || async {
                let request_id = session.next_id();
                match config_id.as_str() {
                    CONFIG_ID_MODEL => {
                        session
                            .send(&Request::SetModel {
                                id: request_id,
                                model: value.clone(),
                                persist_default: true,
                            })
                            .await?;
                        wait_for_model_changed(&session, request_id).await
                    }
                    CONFIG_ID_EFFORT => {
                        session
                            .send(&Request::SetReasoningEffort {
                                id: request_id,
                                effort: value.clone(),
                                target_session_id: None,
                            })
                            .await?;
                        wait_for_effort_changed(&session, request_id).await
                    }
                    other => Err(anyhow::anyhow!("__unknown__{other}")),
                }
            })
            .await;

        match apply_result {
            Ok(()) => {
                let config_options = session_config_options(&*session.ui_state.lock().await);
                // The spec requires the full option set in the response itself.
                self.write_result(id, json!({ "configOptions": config_options }))
                    .await?;
                self.write_notification(
                    "session/update",
                    json!({
                        "sessionId": session.session_id,
                        "update": {
                            "sessionUpdate": "config_option_update",
                            "configOptions": config_options,
                        }
                    }),
                )
                .await?;
            }
            Err(err) => {
                // Unknown config ids and unsupported values are client errors
                // (-32602); everything else stays a server error.
                let message = format!("Failed to set {config_id}: {err:#}");
                if let Some(inner) = err.chain().find_map(|cause| {
                    cause
                        .to_string()
                        .strip_prefix("__unknown__")
                        .map(str::to_string)
                }) {
                    self.write_error_value(
                        id,
                        JSONRPC_INVALID_PARAMS,
                        format!("Unknown config option id: {inner}"),
                    )
                    .await?;
                } else {
                    self.write_error_value(id, JSONRPC_SERVER_ERROR, message)
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// Compatibility entry points for ACP hosts that implemented the
    /// pre-configOptions model and reasoning controls; normalized through
    /// the standard config option path so both interfaces stay in sync.
    async fn handle_compat_config_option(
        &self,
        mut message: JsonRpcMessage,
        config_id: &str,
        value_fields: &[&str],
        method: &str,
    ) -> Result<()> {
        let value = match compatibility_option_value(&message.params, value_fields, method) {
            Ok(value) => value,
            Err(error) => {
                if let Some(id) = message.id {
                    self.write_error_value(id, JSONRPC_INVALID_PARAMS, error)
                        .await?;
                }
                return Ok(());
            }
        };
        let Some(params) = message.params.as_object_mut() else {
            if let Some(id) = message.id {
                self.write_error_value(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    format!("{method} params must be an object"),
                )
                .await?;
            }
            return Ok(());
        };
        params.insert("configId".to_string(), Value::String(config_id.to_string()));
        params.insert("value".to_string(), Value::String(value));
        self.handle_set_config_option(message).await
    }

    async fn write_available_commands(&self, session_id: &str) -> Result<()> {
        let skills = {
            let sessions = self.sessions.lock().await;
            sessions.get(session_id).map(|session| session.skills())
        }
        .unwrap_or_default();
        let mut commands = acp_available_commands();
        commands.extend(acp_skill_commands(&skills));
        self.write_notification(
            "session/update",
            json!({
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "available_commands_update",
                    "availableCommands": commands,
                }
            }),
        )
        .await
    }

    async fn ensure_daemon(&self) -> Result<()> {
        if dispatch::server_is_running().await {
            return Ok(());
        }
        dispatch::spawn_server(
            &self.provider_choice,
            self.model.as_deref(),
            self.provider_profile.as_deref(),
        )
        .await
    }

    async fn connect_daemon(&self) -> Result<(ReadHalf, WriteHalf)> {
        let socket = match &self.socket_override {
            Some(socket) => socket.clone(),
            None => {
                // `spawn_server` waits out an in-progress reload handoff.
                self.ensure_daemon().await?;
                crate::server::socket_path()
            }
        };
        let stream = crate::server::connect_socket(&socket).await?;
        Ok(stream.into_split())
    }

    /// Reattach `session` after its daemon connection dropped (shared daemon
    /// restart). The daemon persists sessions, so this resubscribes to the
    /// same session id on a new socket, like a TUI client reconnecting.
    async fn reconnect_session(&self, session: &DaemonSession) -> Result<()> {
        let cwd = session
            .working_dir
            .clone()
            .context("ACP session has no working directory to reattach with")?;
        crate::logging::warn(&format!(
            "ACP: daemon connection lost for session {}; reattaching",
            session.session_id
        ));
        let (reader, mut writer) = self.connect_daemon().await?;
        let mut events = session::spawn_pump(reader);
        let resume_id = 1;
        let mut json = serde_json::to_string(&Request::Subscribe {
            supports_decisions: self.elicitation_form.load(Ordering::SeqCst),
            system_prompt: None,
            tool_allowlist: None,
            supports_pdf_panels: false,
            supports_user_response: false,
            supports_server_failover: true,
            supports_turn_identity: false,
            crash_on_disconnect: false,
            continue_on_disconnect: false,
            id: resume_id,
            working_dir: Some(cwd.display().to_string()),
            selfdev: None,
            target_session_id: Some(session.session_id.clone()),
            client_instance_id: Some("acp".to_string()),
            client_has_local_history: false,
            history_base: None,
            allow_session_takeover: false,
            terminal_env: crate::terminal_launch::snapshot_client_terminal_env(),
            client_name: None,
        })?;
        json.push('\n');
        {
            use tokio::io::AsyncWriteExt;
            writer.write_all(json.as_bytes()).await?;
            writer.flush().await?;
        }
        let mut fresh_state = SessionUiState::default();
        loop {
            let event = match events.recv().await {
                Some(Ok(event)) => event,
                Some(Err(err)) => anyhow::bail!(err),
                None => anyhow::bail!("Jcode daemon disconnected while reattaching"),
            };
            match event {
                ServerEvent::Ack { .. } => {}
                ServerEvent::History {
                    session_id,
                    provider_name,
                    provider_model,
                    available_models,
                    reasoning_effort,
                    ..
                } => {
                    if session_id != session.session_id {
                        anyhow::bail!(
                            "daemon reattached session {} instead of {}",
                            session_id,
                            session.session_id
                        );
                    }
                    fresh_state = SessionUiState::from_history_fields(
                        provider_name,
                        provider_model,
                        available_models,
                        reasoning_effort,
                    );
                }
                ServerEvent::Done { id } if id == resume_id => break,
                ServerEvent::Error { id, message, .. } if id == resume_id => {
                    anyhow::bail!(message);
                }
                _ => {}
            }
        }
        session.replace_connection(events, writer).await;
        // Keep the previous model state if the reattach did not report one.
        if fresh_state.model.is_some() {
            *session.ui_state.lock().await = fresh_state;
            self.write_config_option_update(session).await?;
        }
        crate::logging::info(&format!(
            "ACP: reattached session {} to the daemon",
            session.session_id
        ));
        Ok(())
    }

    /// Run a daemon request, reattaching and retrying once if the connection
    /// turned out to be dead. Only for requests that are safe to repeat.
    async fn with_reconnect<T, F, Fut>(&self, session: &DaemonSession, mut op: F) -> Result<T>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<T>>,
    {
        match op().await {
            Err(err) if is_daemon_disconnect(&err) => {
                self.reconnect_session(session).await.with_context(|| {
                    format!("{err:#}; reattaching to the restarted daemon failed")
                })?;
                op().await
            }
            other => other,
        }
    }

    async fn create_new_session(&self, cwd: PathBuf) -> Result<DaemonSession> {
        let (reader, writer) = self.connect_daemon().await?;
        self.create_new_session_connected(cwd, reader, writer).await
    }

    async fn create_new_session_connected(
        &self,
        cwd: PathBuf,
        reader: ReadHalf,
        writer: WriteHalf,
    ) -> Result<DaemonSession> {
        let session = DaemonSession::new(String::new(), reader, writer, 2);
        let subscribe_id = 1;
        session
            .send(&acp_subscription(self, subscribe_id, &cwd, None))
            .await?;
        self.wait_for_done(&session, subscribe_id).await?;
        let history = self.request_history(&session).await?;
        let (session_id, ui_state) = match history {
            ServerEvent::History {
                session_id,
                provider_name,
                provider_model,
                available_models,
                reasoning_effort,
                ..
            } => (
                session_id,
                SessionUiState::from_history_fields(
                    provider_name,
                    provider_model,
                    available_models,
                    reasoning_effort,
                ),
            ),
            other => anyhow::bail!("expected history after session creation, got {other:?}"),
        };
        Ok(session
            .finalize(session_id)
            .with_ui_state(ui_state)
            .with_working_dir(cwd)
            .configure_mapper(
                self.profile,
                self.notices_enabled.load(Ordering::Relaxed),
                self.subagents_supported(),
                self.compaction_supported(),
                self.plan_supported(),
            ))
    }

    async fn attach_existing_session(
        &self,
        target_session_id: String,
        cwd: PathBuf,
        replay_history: bool,
    ) -> Result<DaemonSession> {
        let (reader, writer) = self.connect_daemon().await?;
        self.attach_existing_session_connected(
            target_session_id,
            cwd,
            replay_history,
            reader,
            writer,
        )
        .await
    }

    async fn attach_existing_session_connected(
        &self,
        target_session_id: String,
        cwd: PathBuf,
        replay_history: bool,
        reader: ReadHalf,
        writer: WriteHalf,
    ) -> Result<DaemonSession> {
        let mut session = DaemonSession::new(String::new(), reader, writer, 2);
        // Saved todos replay before the load response; configure the mapper
        // up front so a plan-capable client receives `plan_update` (not the
        // baseline `plan`) for the restored plan.
        session
            .mapper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .reconfigure(
                self.profile,
                self.notices_enabled.load(Ordering::Relaxed),
                self.subagents_supported(),
                self.compaction_supported(),
                self.plan_supported(),
            );
        let resume_id = 1;
        session
            .send(&acp_subscription(
                self,
                resume_id,
                &cwd,
                Some(target_session_id.clone()),
            ))
            .await?;

        let mut attached_id = target_session_id.clone();
        let mut ui_state = SessionUiState::default();
        // Events can arrive before the History event that reveals the real
        // session id (e.g. the saved todo snapshot). Buffer them so they are
        // forwarded under the correct id instead of the empty placeholder.
        let mut pre_history_events: Vec<ServerEvent> = Vec::new();
        loop {
            let event = session.read_event().await?;
            match event {
                ServerEvent::Ack { .. } => {}
                ServerEvent::History {
                    session_id,
                    messages,
                    provider_name,
                    provider_model,
                    available_models,
                    reasoning_effort,
                    ..
                } => {
                    attached_id = session_id.clone();
                    // Mapped updates before Done need the real id, not the
                    // empty placeholder the session was constructed with.
                    session.session_id = session_id.clone();
                    if attached_id != target_session_id {
                        // The daemon silently starts a fresh session for an
                        // unknown id; a load/resume must never bind a
                        // different conversation than the one requested.
                        return Err(WrongSessionAttached {
                            attached_id,
                            target_id: target_session_id,
                        }
                        .into());
                    }
                    // map_swarm_status matches members against the mapper's
                    // root id; leaving it empty until finalize would claim
                    // root members of unrelated swarms for a SwarmStatus
                    // that arrives before Done.
                    session
                        .mapper
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .set_session_id(session_id.clone());
                    ui_state = SessionUiState::from_history_fields(
                        provider_name,
                        provider_model,
                        available_models,
                        reasoning_effort,
                    );
                    if replay_history {
                        self.replay_history(&session_id, messages).await?;
                    }
                    for buffered in std::mem::take(&mut pre_history_events) {
                        self.forward_mapped_event(&session, buffered.clone())
                            .await?;
                        if self.profile.is_extended() {
                            self.write_jcode_extension_event(&attached_id, &buffered)
                                .await?;
                        }
                    }
                }
                ServerEvent::Done { id } if id == resume_id => break,
                ServerEvent::Error { id, message, .. } if id == resume_id => {
                    anyhow::bail!(message);
                }
                other => {
                    if session.session_id.is_empty() {
                        pre_history_events.push(other);
                        continue;
                    }
                    // Replay already covered the conversation; a live message
                    // or tool update forwarded now would arrive after the load
                    // response, which the spec forbids. Defer instead of
                    // dropping so the next turn replays the content (F-3);
                    // session-state kinds (todos, renames, usage) still
                    // forward.
                    if replay_history && session.event_carries_history(&other) {
                        session
                            .deferred_history
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(other);
                        continue;
                    }
                    // The daemon sends the saved todo snapshot before Done on
                    // resume; dropping it here hides the saved plan until the
                    // next todo change.
                    self.forward_mapped_event(&session, other.clone()).await?;
                    if self.profile.is_extended() {
                        self.write_jcode_extension_event(&attached_id, &other)
                            .await?;
                    }
                }
            }
        }

        Ok(session
            .finalize(attached_id)
            .with_ui_state(ui_state)
            .with_working_dir(cwd)
            .configure_mapper(
                self.profile,
                self.notices_enabled.load(Ordering::Relaxed),
                self.subagents_supported(),
                self.compaction_supported(),
                self.plan_supported(),
            ))
    }

    async fn replay_history(
        &self,
        session_id: &str,
        messages: Vec<crate::protocol::HistoryMessage>,
    ) -> Result<()> {
        // The full conversation replays before the response: text per record
        // under a unique messageId, plus every persisted tool call so clients
        // reconstruct the transcript, not just the prose. The saved todo plan
        // is replayed separately by the forwarded Todos event on attach.
        for (record, message) in messages.iter().enumerate() {
            let update_name = match message.role.as_str() {
                "user" => "user_message_chunk",
                "assistant" => "agent_message_chunk",
                _ => "agent_message_chunk",
            };
            let message_id = format!("jcode-history-{record}");
            self.write_notification(
                "session/update",
                json!({
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": update_name,
                        "messageId": message_id,
                        "content": {
                            "type": "text",
                            "text": message.content,
                        }
                    }
                }),
            )
            .await?;
            for (index, call) in message
                .tool_calls
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .enumerate()
            {
                self.write_notification(
                    "session/update",
                    json!({
                        "sessionId": session_id,
                        "update": {
                            "sessionUpdate": "tool_call",
                            "toolCallId": format!("{message_id}:{index}:{call}"),
                            "title": tool_title(call),
                            "kind": tool_kind(call),
                            "status": "completed",
                        }
                    }),
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn run_prompt(
        &self,
        rpc_id: Value,
        session: Arc<DaemonSession>,
        text: String,
        images: Vec<(String, String)>,
        explicit_skill: Option<String>,
    ) -> Result<()> {
        if let Some(command) = parse_acp_slash_command(&text) {
            if let Ok(AcpSlashCommand::Poke(arg)) = &command {
                return self.run_poke_command(rpc_id, session, arg.clone()).await;
            }
            let response = match command {
                Ok(command) => self.run_session_command(&session, command).await,
                Err(err) => Err(err),
            };
            cleanup_prompt_state(&session).await;
            let response = match response {
                Ok(response) => response,
                Err(err) => {
                    self.log_poke_drain_failure(self.drain_queued_poke_commands(&session).await);
                    return Err(err);
                }
            };
            self.write_notification(
                "session/update",
                json!({
                    "sessionId": session.session_id,
                    "update": agent_message_chunk(response),
                }),
            )
            .await?;
            self.write_result(rpc_id, prompt_response("end_turn", &TurnUsage::default()))
                .await?;
            self.log_poke_drain_failure(self.drain_queued_poke_commands(&session).await);
            return Ok(());
        }

        // Explicit client metadata wins. Otherwise resolve `/skill [prompt]`
        // (or `$skill [prompt]`, as some ACP hosts serialize command names)
        // against the session's registry. Unknown or path-like slash text is
        // passed through to the model unchanged.
        let mut text = text;
        let skills = session.skills();
        let selected_skill = match explicit_skill {
            Some(name) => Some(name),
            None => match resolve_acp_skill_invocation(&skills, &text) {
                Some((name, prompt)) => {
                    text = prompt.unwrap_or_default();
                    Some(name)
                }
                None => None,
            },
        };
        if let Some(name) = selected_skill {
            let Some(skill) = skills.get(&name) else {
                cleanup_prompt_state(&session).await;
                self.write_error_value(
                    rpc_id,
                    JSONRPC_INVALID_PARAMS,
                    format!("Unknown skill: {name}"),
                )
                .await?;
                self.log_poke_drain_failure(self.drain_queued_poke_commands(&session).await);
                return Ok(());
            };
            let notice = format!("Activated skill: {} - {}", skill.name, skill.description);
            *session.active_skill.lock().await = Some(name);
            self.write_notification(
                "session/update",
                json!({
                    "sessionId": session.session_id,
                    "update": agent_message_chunk(format!("{notice}\n\n")),
                }),
            )
            .await?;
            if text.trim().is_empty() && images.is_empty() {
                // Bare `/skill`: select it for the following prompts, like the TUI.
                cleanup_prompt_state(&session).await;
                self.write_result(rpc_id, prompt_response("end_turn", &TurnUsage::default()))
                    .await?;
                self.log_poke_drain_failure(self.drain_queued_poke_commands(&session).await);
                return Ok(());
            }
        }
        let active_skill = session.active_skill.lock().await.clone();

        // Replay history-kind events that arrived while idle (post-load
        // late chunks, swarm notices) now that a turn is open, so the client
        // keeps the content without spec-illegal out-of-turn updates.
        let deferred: Vec<ServerEvent> = std::mem::take(
            &mut *session
                .deferred_history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for event in deferred {
            self.forward_mapped_event(&session, event.clone()).await?;
            if self.profile.is_extended() {
                self.write_jcode_extension_event(&session.session_id, &event)
                    .await?;
            }
        }

        let prompt_id = session.next_id();
        session.cancel_requested.store(false, Ordering::SeqCst);
        *session.active_prompt_id.lock().await = Some(prompt_id);

        let request = Request::Message {
            id: prompt_id,
            jarvis_voice: false,
            content: text,
            images,
            system_reminder: None,
            active_skill,
            no_reply: false,
        };
        // An idle session's socket may have died with a daemon restart. A write
        // to the closed socket fails (EPIPE) without reaching any daemon, so it
        // is safe to reattach and send once more.
        let send_result = self
            .with_reconnect(&session, || session.send_prompt(&request))
            .await;
        match send_result {
            Ok(true) => {}
            Ok(false) => {
                self.finish_turn(&session, false).await?;
                cleanup_prompt_state(&session).await;
                self.write_result(rpc_id, prompt_response("cancelled", &TurnUsage::default()))
                    .await?;
                self.log_poke_drain_failure(self.drain_queued_poke_commands(&session).await);
                return Ok(());
            }
            Err(err) => {
                let _ = self.finish_turn(&session, true).await;
                cleanup_prompt_state(&session).await;
                self.log_poke_drain_failure(self.drain_queued_poke_commands(&session).await);
                return Err(err);
            }
        }

        self.stream_turn_until_done(&session, rpc_id, prompt_id)
            .await?;
        Ok(())
    }

    async fn stream_turn_until_done(
        &self,
        session: &DaemonSession,
        rpc_id: Value,
        prompt_id: u64,
    ) -> Result<()> {
        let mut outcome = TurnOutcome::default();
        let mut turn_usage = TurnUsage::default();
        loop {
            let event = match session.read_event().await {
                Ok(event) => event,
                Err(err) if is_daemon_disconnect(&err) => {
                    // The daemon took the prompt, then went away. Whether the
                    // turn ran or its user message was persisted is unknown,
                    // so never resend it. Reattach so the session keeps
                    // working, and let the client decide whether to resend.
                    let reattach = self.reconnect_session(session).await;
                    let _ = self.finish_turn(session, true).await;
                    cleanup_prompt_state(session).await;
                    self.log_poke_drain_failure(
                        Box::pin(self.drain_queued_poke_commands(session)).await,
                    );
                    return Err(match reattach {
                        Ok(()) => err.context(
                            "Jcode daemon restarted during this turn; the session was \
                             reattached, resend the prompt to continue",
                        ),
                        Err(reattach_err) => err.context(format!(
                            "Jcode daemon restarted during this turn and reattaching \
                             failed: {reattach_err:#}"
                        )),
                    });
                }
                Err(err) => {
                    let _ = self.finish_turn(session, true).await;
                    cleanup_prompt_state(session).await;
                    self.log_poke_drain_failure(
                        Box::pin(self.drain_queued_poke_commands(session)).await,
                    );
                    return Err(err);
                }
            };
            if self.profile.is_extended() {
                self.write_jcode_extension_event(&session.session_id, &event)
                    .await?;
            }
            outcome.observe(&event, prompt_id);
            match event {
                ServerEvent::Ack { .. } => {}
                ServerEvent::DecisionRequest {
                    request_id,
                    question,
                    tool_call_id: _,
                    options,
                } => {
                    // Forward out-of-band: awaiting the form reply inline would
                    // stall this loop. The epoch read before the spawn lets
                    // cancel_pending_requests also retire a spawned waiter that
                    // has not registered yet.
                    let epoch = self.session_cancel_epoch(&session.session_id).await;
                    let runtime = self.clone();
                    let decision_session = {
                        let sessions = self.sessions.lock().await;
                        sessions.get(&session.session_id).cloned()
                    };
                    if let Some(decision_session) = decision_session {
                        tokio::spawn(async move {
                            if let Err(err) = runtime
                                .handle_decision_request(
                                    &decision_session,
                                    request_id,
                                    question,
                                    options,
                                    epoch,
                                )
                                .await
                            {
                                crate::logging::warn(&format!(
                                    "Decision forwarding failed: {err:#}"
                                ));
                            }
                        });
                    } else {
                        session
                            .send(&Request::DecisionResponse {
                                id: session.next_id(),
                                request_id,
                                choice: crate::protocol::DecisionChoice::Dismissed,
                            })
                            .await?;
                    }
                }
                ServerEvent::Done { id } if id == prompt_id => break,
                ServerEvent::Interrupted
                | ServerEvent::TurnStopped { .. }
                | ServerEvent::ProviderGuardrail { .. } => {}
                ServerEvent::Error { id, message, .. } if id == prompt_id => {
                    self.cancel_pending_requests(&session.session_id).await;
                    if session.cancel_requested.load(Ordering::SeqCst) {
                        // Cancellation-induced failures still complete as cancelled.
                        // The client pre-marked its tools on session/cancel, so
                        // only buffer cleanup runs here.
                        self.finish_turn(session, false).await?;
                        cleanup_prompt_state(session).await;
                        self.write_result(rpc_id, prompt_response("cancelled", &turn_usage))
                            .await?;
                        self.log_poke_drain_failure(
                            Box::pin(self.drain_queued_poke_commands(session)).await,
                        );
                        return Ok(());
                    }
                    self.finish_turn(session, true).await?;
                    cleanup_prompt_state(session).await;
                    self.write_error_value(rpc_id, JSONRPC_SERVER_ERROR, message)
                        .await?;
                    self.log_poke_drain_failure(
                        Box::pin(self.drain_queued_poke_commands(session)).await,
                    );
                    return Ok(());
                }
                ServerEvent::KvCacheRequest { .. } | ServerEvent::RetryRollback { .. } => {
                    turn_usage.begin_call();
                }
                ServerEvent::TokenUsage {
                    input,
                    output,
                    cache_read_input,
                    cache_creation_input,
                    effective_budget,
                } => {
                    turn_usage.observe_snapshot(
                        input,
                        output,
                        cache_read_input,
                        cache_creation_input,
                    );
                    let (provider_name, context_limit) = {
                        let state = session.ui_state.lock().await;
                        (
                            state.provider_name.clone().unwrap_or_default(),
                            state.context_limit(),
                        )
                    };
                    let used = crate::compaction::effective_context_tokens_from_usage(
                        &provider_name,
                        input,
                        cache_read_input,
                        cache_creation_input,
                    );
                    // The per-call token detail rides on the standard
                    // usage_update's extension channel; `used`/`size` stay the
                    // only root fields the ACP schema defines.
                    let mut update = json!({
                        "sessionUpdate": "usage_update",
                        "used": used,
                        "size": context_limit,
                    });
                    if let Some(object) = update.as_object_mut() {
                        object.insert(
                            "_meta".to_string(),
                            json!({
                                "com.jcode/tokenUsage": {
                                    "input": input,
                                    "output": output,
                                    "cache_read_input": cache_read_input,
                                    "cache_creation_input": cache_creation_input,
                                    "effective_budget": effective_budget,
                                }
                            }),
                        );
                    }
                    self.write_notification(
                        "session/update",
                        json!({
                            "sessionId": session.session_id,
                            "update": update,
                        }),
                    )
                    .await?;
                }
                ServerEvent::ModelChanged {
                    model,
                    provider_name,
                    error,
                    reasoning_effort,
                    ..
                } => {
                    // Mid-prompt model changes happen on provider failover;
                    // keep the selector in sync.
                    if error.is_none() {
                        let config_options = {
                            let mut state = session.ui_state.lock().await;
                            state.apply_model_changed(model, provider_name, reasoning_effort);
                            session_config_options(&state)
                        };
                        if !config_options.is_empty() {
                            self.write_notification(
                                "session/update",
                                json!({
                                    "sessionId": session.session_id,
                                    "update": {
                                        "sessionUpdate": "config_option_update",
                                        "configOptions": config_options,
                                    }
                                }),
                            )
                            .await?;
                        }
                    }
                }
                other => {
                    self.forward_mapped_event(session, other).await?;
                }
            }
        }

        let cancel_requested = session.cancel_requested.load(Ordering::SeqCst);
        let stop_reason = outcome.stop_reason(cancel_requested);
        // The client pre-marks its own tools on session/cancel; any other
        // open tool here is a daemon-side straggler needing a terminal update.
        self.finish_turn(session, !cancel_requested).await?;
        self.cancel_pending_requests(&session.session_id).await;
        cleanup_prompt_state(session).await;
        self.write_result(rpc_id, prompt_response(stop_reason, &turn_usage))
            .await?;
        self.log_poke_drain_failure(Box::pin(self.drain_queued_poke_commands(session)).await);
        Ok(())
    }

    /// Flush end-of-turn mapper cleanup: tools that never finished would stay
    /// `in_progress` in the client forever. The mapper guard is dropped before
    /// the first write, matching `forward_mapped_event`.
    async fn finish_turn(&self, session: &DaemonSession, close_open_tools: bool) -> Result<()> {
        let updates = session
            .mapper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .turn_ended(close_open_tools);
        for update in updates {
            self.write_notification(
                "session/update",
                json!({
                    "sessionId": session.session_id,
                    "update": update,
                }),
            )
            .await?;
        }
        Ok(())
    }

    /// Map a daemon event through the session's mapper and forward the ACP
    /// updates. The mapper guard is dropped before the first write so no
    /// std mutex is held across an await.
    async fn forward_mapped_event(
        &self,
        session: &DaemonSession,
        event: ServerEvent,
    ) -> Result<()> {
        let updates = session
            .mapper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .map_event(event);
        for update in updates {
            self.write_notification(
                "session/update",
                json!({
                    "sessionId": session.session_id,
                    "update": update,
                }),
            )
            .await?;
        }
        Ok(())
    }

    /// Forward queued daemon events for sessions with no prompt in flight.
    /// Unmappable events are discarded, matching the turn loop.
    async fn drain_idle_sessions(&self) -> Result<()> {
        const IDLE_DRAIN_EVENT_LIMIT: usize = 512;
        let idle: Vec<Arc<DaemonSession>> = {
            let sessions = self.sessions.lock().await;
            sessions
                .values()
                .filter(|session| !session.prompt_running.load(Ordering::SeqCst))
                .cloned()
                .collect()
        };
        for session in idle {
            for _ in 0..IDLE_DRAIN_EVENT_LIMIT {
                let Some(event) = session.try_read_event() else {
                    break;
                };
                // History-kind updates are illegal outside a turn, and a
                // load replay makes them duplicates of the restored
                // transcript. Defer instead of dropping: the next prompt
                // start replays them inside a legal turn (F-3).
                if session.event_carries_history(&event) {
                    session
                        .deferred_history
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(event);
                    continue;
                }
                if self.profile.is_extended() {
                    self.write_jcode_extension_event(&session.session_id, &event)
                        .await?;
                }
                self.forward_mapped_event(&session, event).await?;
            }
        }
        Ok(())
    }

    async fn run_session_command(
        &self,
        session: &DaemonSession,
        command: AcpSlashCommand,
    ) -> Result<String> {
        match command {
            AcpSlashCommand::Model(None) => {
                let state = session.ui_state.lock().await;
                Ok(match state.model.as_deref() {
                    Some(model) => format!("Current model: `{model}`"),
                    None => "The daemon did not report a current model.".to_string(),
                })
            }
            AcpSlashCommand::Model(Some(model)) => {
                let id = session.next_id();
                session
                    .send(&Request::SetModel {
                        id,
                        model: model.clone(),
                        persist_default: true,
                    })
                    .await?;
                wait_for_model_changed(session, id).await?;
                self.write_config_option_update(session).await?;
                let selected = session.ui_state.lock().await.model.clone().unwrap_or(model);
                Ok(format!("Switched model to `{selected}`."))
            }
            AcpSlashCommand::Models => {
                let event = self.request_model_catalog(session).await?;
                let ServerEvent::History {
                    provider_name,
                    provider_model,
                    available_models,
                    ..
                } = event
                else {
                    unreachable!("request_model_catalog only returns history")
                };
                let (current, models) = {
                    let mut state = session.ui_state.lock().await;
                    if provider_name.is_some() {
                        state.provider_name = provider_name;
                    }
                    if provider_model.is_some() {
                        state.model = provider_model;
                    }
                    state.available_models = available_models;
                    (state.model.clone(), state.available_models.clone())
                };
                self.write_config_option_update(session).await?;
                Ok(format_model_catalog(current.as_deref(), &models))
            }
            AcpSlashCommand::Effort(None) => {
                let state = session.ui_state.lock().await;
                let current = state
                    .reasoning_effort
                    .as_deref()
                    .unwrap_or("provider default");
                let available = available_efforts(&state);
                if available.is_empty() {
                    Ok(format!("Current reasoning effort: `{current}`."))
                } else {
                    Ok(format!(
                        "Current reasoning effort: `{current}`. Available: {}.",
                        available
                            .iter()
                            .map(|effort| format!("`{effort}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                }
            }
            AcpSlashCommand::Effort(Some(effort)) => {
                let id = session.next_id();
                session
                    .send(&Request::SetReasoningEffort {
                        id,
                        effort: effort.clone(),
                        target_session_id: None,
                    })
                    .await?;
                wait_for_effort_changed(session, id).await?;
                self.write_config_option_update(session).await?;
                let selected = session
                    .ui_state
                    .lock()
                    .await
                    .reasoning_effort
                    .clone()
                    .unwrap_or(effort);
                Ok(format!("Set reasoning effort to `{selected}`."))
            }
            AcpSlashCommand::Poke(_) => anyhow::bail!("/poke uses the dedicated command path"),
        }
    }

    async fn write_config_option_update(&self, session: &DaemonSession) -> Result<()> {
        let config_options = session_config_options(&*session.ui_state.lock().await);
        self.write_notification(
            "session/update",
            json!({
                "sessionId": session.session_id,
                "update": {
                    "sessionUpdate": "config_option_update",
                    "configOptions": config_options,
                }
            }),
        )
        .await
    }

    async fn write_result(&self, id: Value, result: Value) -> Result<()> {
        self.write_value(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }))
        .await
    }

    async fn write_error_value(&self, id: Value, code: i64, message: String) -> Result<()> {
        self.write_value(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message,
            }
        }))
        .await
    }

    async fn write_notification(&self, method: &str, params: Value) -> Result<()> {
        self.write_value(json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .await
    }

    /// Events whose mapped updates a wait loop may forward: notifications,
    /// and swarm snapshots, the only other event kind whose updates carry
    /// subagent/session status (child completions) instead of conversation
    /// history; reply-shaped events stay deferred to the request's response.
    fn wait_forwardable(event: &ServerEvent) -> bool {
        matches!(
            event,
            ServerEvent::Notification { .. } | ServerEvent::SwarmStatus { .. }
        )
    }

    /// Reads the next daemon event outside a prompt, forwarding notification
    /// updates instead of dropping them: model/effort switches and catalog
    /// fetches can land while a background task is spamming notices.
    async fn read_event_mapped(&self, session: &DaemonSession) -> Result<ServerEvent> {
        let event = session.read_event().await?;
        // Every event updates the mapper (its dedupe memory resets on
        // non-notifications); waits answer a single request, so only
        // state-bearing updates are forwarded: notifications, plus swarm
        // snapshots whose subagent/session status changes would otherwise be
        // cached then dedupe-suppressed before the wait's reply arrives.
        let forward = Self::wait_forwardable(&event);
        let updates = {
            // Poisoning only happens after a panic while holding the lock,
            // which would already have torn down the runtime.
            let mut mapper = session
                .mapper
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            mapper.map_event(event.clone())
        };
        if forward {
            for update in updates {
                self.write_notification(
                    "session/update",
                    json!({"sessionId": session.session_id, "update": update}),
                )
                .await?;
            }
        }
        Ok(event)
    }

    async fn write_jcode_extension_event(
        &self,
        session_id: &str,
        event: &ServerEvent,
    ) -> Result<()> {
        self.write_notification(
            "_com.jcode/server_event",
            json!({
                "sessionId": session_id,
                "event": serde_json::to_value(event).unwrap_or(Value::Null),
            }),
        )
        .await
    }

    async fn write_value(&self, value: Value) -> Result<()> {
        let mut stdout = self.stdout.lock().await;
        let mut line = serde_json::to_string(&value)?;
        line.push('\n');
        stdout.write_all(line.as_bytes()).await?;
        stdout.flush().await?;
        Ok(())
    }

    async fn wait_for_done(&self, session: &DaemonSession, request_id: u64) -> Result<()> {
        loop {
            match self.read_event_mapped(session).await? {
                ServerEvent::Ack { .. } => {}
                ServerEvent::Done { id } if id == request_id => return Ok(()),
                ServerEvent::Error { id, message, .. } if id == request_id => {
                    anyhow::bail!(message)
                }
                _ => {}
            }
        }
    }

    async fn request_history(&self, session: &DaemonSession) -> Result<ServerEvent> {
        let id = session.next_id();
        session.send(&Request::GetHistory { id }).await?;
        loop {
            match self.read_event_mapped(session).await? {
                ServerEvent::Ack { .. } => {}
                event @ ServerEvent::History { id: event_id, .. } if event_id == id => {
                    return Ok(event);
                }
                ServerEvent::Error {
                    id: event_id,
                    message,
                    ..
                } if event_id == id => anyhow::bail!(message),
                _ => {}
            }
        }
    }

    async fn request_model_catalog(&self, session: &DaemonSession) -> Result<ServerEvent> {
        let id = session.next_id();
        session
            .send(&Request::GetModelCatalog {
                id,
                subscribe_usage_updates: false,
            })
            .await?;
        loop {
            match self.read_event_mapped(session).await? {
                ServerEvent::Ack { .. } => {}
                event @ ServerEvent::History { id: event_id, .. } if event_id == id => {
                    return Ok(event);
                }
                ServerEvent::Error {
                    id: event_id,
                    message,
                    ..
                } if event_id == id => anyhow::bail!(message),
                _ => {}
            }
        }
    }
}

/// Build the same capability-aware subscription for new and resumed sessions.
fn acp_subscription(
    runtime: &AcpRuntime,
    id: u64,
    cwd: &std::path::Path,
    target_session_id: Option<String>,
) -> Request {
    Request::Subscribe {
        supports_decisions: runtime.elicitation_form.load(Ordering::SeqCst),
        system_prompt: None,
        tool_allowlist: None,
        supports_pdf_panels: false,
        supports_user_response: false,
        supports_server_failover: true,
        supports_turn_identity: false,
        crash_on_disconnect: false,
        continue_on_disconnect: false,
        id,
        working_dir: Some(cwd.display().to_string()),
        selfdev: None,
        target_session_id,
        client_instance_id: Some("acp".to_string()),
        client_has_local_history: false,
        history_base: None,
        allow_session_takeover: false,
        terminal_env: crate::terminal_launch::snapshot_client_terminal_env(),
        client_name: None,
    }
}

mod session_configuration;
use session_configuration::*;

struct EventMapper {
    session_id: String,
    profile: AcpProfile,
    notices_enabled: bool,
    /// Whether the client advertised `session.compaction`, gating the
    /// `compaction_update` / `compaction_summary_chunk` variants.
    compaction_enabled: bool,
    /// Daemon compaction sequence -> opaque ACP compactionId, so a
    /// compaction's in-progress and terminal updates share one stable id.
    compaction_ids: HashMap<u64, String>,
    last_memory_state: Option<&'static str>,
    /// Last consecutive notification identity (session, sender, type tag,
    /// message), so identical repeats (progress spam) are dropped instead of
    /// re-notifying, while two headless workers reporting the same text
    /// consecutively stay distinct. Any other event clears it: only an
    /// unbroken run of the same notification is treated as a repeat.
    last_notification: Option<(String, Option<String>, Option<String>, String)>,
    current_tool_id: Option<String>,
    tool_inputs: HashMap<String, String>,
    /// Last content sent per tool call, so later images keep its text.
    tool_contents: HashMap<String, Vec<Value>>,
    /// Tool ids started this turn but not yet reported done, in start order.
    /// Turn-end cleanup closes them so aborted tools cannot stay
    /// `in_progress` in the client forever.
    open_tools: Vec<String>,
    /// Whether the ACP client advertised the `subagents` capability, gating
    /// `subagent_update` notifications per the ACP v1 spec.
    subagents_supported: bool,
    /// Whether the ACP client advertised the unstable `plan` capability,
    /// switching todo snapshots from the baseline `plan` update to the
    /// identified `plan_update` form.
    plan_supported: bool,
    /// Child session IDs already announced with a `subagent_update`, so the
    /// announcement (title/description) is sent once before state patches.
    announced_subagents: HashSet<String>,
    /// Last full state snapshot per child, so repeated broadcasts of the
    /// same lifecycle state do not spam identical patch updates.
    subagent_states: HashMap<String, String>,
    /// Session working directory reported by the ACP client, announced as
    /// the `cwd` of spawned subagents (they inherit the parent's root).
    working_dir: Option<String>,
}

mod event_mapper;
mod poke;
mod session_list;

fn parse_json_object(input: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(input).ok()?;
    value.as_object()?;
    Some(value)
}

fn compatibility_option_value(
    params: &Value,
    value_fields: &[&str],
    method: &str,
) -> std::result::Result<String, String> {
    if !params.is_object() {
        return Err(format!("{method} params must be an object"));
    }
    value_fields
        .iter()
        .find_map(|field| {
            params
                .get(*field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
        .ok_or_else(|| {
            format!(
                "{method} requires a non-empty string {}",
                value_fields.join(" or ")
            )
        })
}

#[path = "acp_parameter_validation.rs"]
mod parameter_validation;
use parameter_validation::*;
/// Resolve `/name [prompt]` or `$name [prompt]` to a registered skill. Returns
/// `None` for unknown names and path-like text so it reaches the model as-is.
fn resolve_acp_skill_invocation(
    skills: &crate::skill::SkillRegistry,
    text: &str,
) -> Option<(String, Option<String>)> {
    let trimmed = text.trim_end();
    // Like built-in commands, a leading space escapes skill interpretation.
    let normalized = if let Some(rest) = trimmed.strip_prefix('$') {
        format!("/{rest}")
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        return None;
    };
    let invocation = skills.resolve_invocation(&normalized)?;
    skills.get(invocation.name)?;
    Some((
        invocation.name.to_string(),
        invocation.prompt.map(str::to_string),
    ))
}

/// ACP `availableCommands` entries for installed skills. Skills whose names
/// contain whitespace or shadow built-in commands are not advertised (they can
/// still be invoked by typing the slash command).
fn acp_skill_commands(skills: &crate::skill::SkillRegistry) -> Vec<Value> {
    const BUILTIN: [&str; 4] = ["model", "models", "effort", "poke"];
    skills
        .list()
        .into_iter()
        .filter(|skill| {
            !skill.name.is_empty()
                && !skill.name.contains(char::is_whitespace)
                && !BUILTIN.contains(&skill.name.as_str())
        })
        .map(|skill| {
            json!({
                "name": skill.name,
                "description": skill.description,
                "input": { "hint": "request for this skill (optional)" },
            })
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
enum AcpSlashCommand {
    Model(Option<String>),
    Models,
    Effort(Option<String>),
    Poke(Option<String>),
}

fn parse_acp_slash_command(text: &str) -> Option<Result<AcpSlashCommand>> {
    // A leading space is the ACP client convention for escaping slash command
    // interpretation and sending the text to the model literally.
    let trimmed = text.trim_end();
    let body = trimmed.strip_prefix('/')?;
    let mut parts = body.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or_default();
    let argument = parts
        .next()
        .map(str::trim)
        .filter(|argument| !argument.is_empty())
        .map(str::to_string);
    match name {
        "model" => Some(Ok(AcpSlashCommand::Model(argument))),
        "models" if argument.is_none() => Some(Ok(AcpSlashCommand::Models)),
        "models" => Some(Err(anyhow::anyhow!("/models does not accept an argument"))),
        "effort" => Some(Ok(AcpSlashCommand::Effort(argument))),
        "poke" => Some(Ok(AcpSlashCommand::Poke(argument))),
        _ => None,
    }
}

#[path = "acp_prompt_content.rs"]
mod prompt_content;
use prompt_content::*;
fn tool_title(name: &str) -> String {
    match name {
        "bash" => "Running shell command".to_string(),
        "read" => "Reading file".to_string(),
        "write" => "Writing file".to_string(),
        "edit" | "multiedit" | "patch" | "apply_patch" | "replace" => "Editing files".to_string(),
        "agentgrep" | "grep" | "glob" | "ls" => "Searching workspace".to_string(),
        "webfetch" | "websearch" => "Fetching web content".to_string(),
        "todo" => "Updating plan".to_string(),
        "bg" => "Managing background tasks".to_string(),
        "skill_manage" => "Loading skill".to_string(),
        "swarm" => "Coordinating agents".to_string(),
        "codemode" => "Running script".to_string(),
        other => other.replace('_', " "),
    }
}

pub(crate) fn tool_kind(name: &str) -> &'static str {
    match name {
        "read" => "read",
        "write" | "edit" | "multiedit" | "patch" | "apply_patch" | "replace" => "edit",
        "bash" | "bg" | "selfdev" | "codemode" => "execute",
        "agentgrep" | "grep" | "glob" | "ls" | "session_search" | "conversation_search" => "search",
        "webfetch" | "websearch" | "codesearch" | "browser" => "fetch",
        "skill_manage" => "read",
        "todo" => "think",
        _ => "other",
    }
}

pub(crate) async fn run_acp_command(
    provider_choice: ProviderChoice,
    model: Option<String>,
    provider_profile: Option<String>,
    explicit_tool_profile: bool,
) -> Result<()> {
    crate::env::set_var("JCODE_NON_INTERACTIVE", "1");
    let acp_config = crate::config::config().acp.clone();
    if !explicit_tool_profile {
        crate::env::set_var("JCODE_TOOL_PROFILE", acp_config.tool_profile.trim());
        crate::config::invalidate_config_cache();
    }
    let profile = AcpProfile::parse(&acp_config.profile);
    AcpRuntime::new(profile, provider_choice, model, provider_profile)
        .run()
        .await
}

#[cfg(test)]
mod turn_envelope_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "acp/tests_elicitation.rs"]
mod tests_elicitation;
#[cfg(all(test, unix))]
#[path = "acp/tests_reconnect.rs"]
mod tests_reconnect;

#[cfg(test)]
#[path = "acp/tests_greptile_fixes.rs"]
mod tests_greptile_fixes;
