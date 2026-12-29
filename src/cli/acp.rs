use super::dispatch;
use super::provider_init::ProviderChoice;
use crate::protocol::{Request, ServerEvent};
use crate::transport::{ReadHalf, WriteHalf};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

const ACP_PROTOCOL_VERSION: u64 = 1;

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_INTERNAL_ERROR: i64 = -32603;
const JSONRPC_SERVER_ERROR: i64 = -32000;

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
        })
    }
}

/// The daemon socket reached EOF, for example because the shared daemon exited
/// or reloaded. Kept distinct from request-level errors reported by a live
/// daemon so callers can reattach the session instead of failing for good.
#[derive(Debug)]
struct DaemonDisconnected;

impl std::fmt::Display for DaemonDisconnected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Jcode daemon disconnected")
    }
}

impl std::error::Error for DaemonDisconnected {}

/// Whether `err` means the daemon connection itself is gone (EOF, broken pipe,
/// reset) rather than a request-level failure reported by a live daemon.
fn is_daemon_disconnect(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause.is::<DaemonDisconnected>() || cause.downcast_ref::<std::io::Error>().is_some()
    })
}

const POKE_QUEUE_CAP: usize = 8;

struct DaemonSession {
    session_id: String,
    reader: Mutex<BufReader<ReadHalf>>,
    writer: Mutex<WriteHalf>,
    next_request_id: AtomicU64,
    active_prompt_id: Mutex<Option<u64>>,
    prompt_running: AtomicBool,
    /// Poke controls received while a prompt owns the reader; replayed when
    /// the running turn finishes.
    queued_poke_commands: Mutex<VecDeque<(Value, Option<String>)>>,
    /// Queued poke controls forwarded mid-stream, keyed by the daemon request
    /// id used to send them. Their replies are routed by the streaming reader;
    /// entries never return to the queue.
    pending_poke_replies: Mutex<HashMap<u64, Value>>,
    /// Set by `session/cancel` while a prompt is running; scoped to that prompt.
    cancel_requested: AtomicBool,
    ui_state: Mutex<SessionUiState>,
    /// Workspace root reported by the ACP client, used to compose the
    /// project-local skill overlay for slash-skill resolution.
    working_dir: Option<PathBuf>,
    /// Sticky skill selection, resent with every prompt. The daemon treats a
    /// missing `active_skill` as "clear the selection", mirroring the TUI.
    active_skill: Mutex<Option<String>>,
    /// Drains daemon events between requests and keeps cross-prompt state.
    idle: IdleDrain,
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

mod usage;
use usage::TurnUsage;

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
    if let Some(usage) = usage.to_acp() {
        response["usage"] = usage;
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

impl DaemonSession {
    fn new(session_id: String, reader: ReadHalf, writer: WriteHalf, next_request_id: u64) -> Self {
        Self {
            session_id,
            reader: Mutex::new(BufReader::new(reader)),
            writer: Mutex::new(writer),
            next_request_id: AtomicU64::new(next_request_id),
            active_prompt_id: Mutex::new(None),
            prompt_running: AtomicBool::new(false),
            queued_poke_commands: Mutex::new(VecDeque::new()),
            pending_poke_replies: Mutex::new(HashMap::new()),
            cancel_requested: AtomicBool::new(false),
            ui_state: Mutex::new(SessionUiState::default()),
            working_dir: None,
            active_skill: Mutex::new(None),
            idle: IdleDrain::default(),
        }
    }

    fn with_working_dir(self, working_dir: PathBuf) -> Self {
        Self {
            working_dir: Some(working_dir),
            ..self
        }
    }

    /// Effective skills for this session: global skills plus the workspace's
    /// project-local overlay, loaded fresh so newly installed skills resolve.
    fn skills(&self) -> crate::skill::SkillRegistry {
        crate::skill::SkillRegistry::load_for_working_dir(self.working_dir.as_deref())
            .unwrap_or_default()
    }

    fn with_ui_state(self, state: SessionUiState) -> Self {
        Self {
            ui_state: Mutex::new(state),
            ..self
        }
    }

    fn next_id(&self) -> u64 {
        self.next_request_id.fetch_add(1, Ordering::Relaxed)
    }

    async fn send(&self, request: &Request) -> Result<()> {
        let mut writer = self.writer.lock().await;
        Self::write_request(&mut writer, request).await
    }

    /// Send a prompt unless `session/cancel` already won the writer lock.
    /// Serializing the check with sends and connection replacement means a
    /// prompt cancelled while the session was reattaching never reaches the
    /// restored daemon, and a later cancel always follows the prompt on the
    /// same connection. Returns whether the prompt was sent.
    async fn send_prompt(&self, request: &Request) -> Result<bool> {
        let mut writer = self.writer.lock().await;
        if self.cancel_requested.load(Ordering::SeqCst) {
            return Ok(false);
        }
        Self::write_request(&mut writer, request).await?;
        Ok(true)
    }

    async fn cancel_prompt(&self) -> Result<()> {
        let mut writer = self.writer.lock().await;
        if !self.prompt_running.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.cancel_requested.store(true, Ordering::SeqCst);
        Self::write_request(&mut writer, &Request::Cancel { id: self.next_id() }).await
    }

    async fn write_request(writer: &mut WriteHalf, request: &Request) -> Result<()> {
        let mut json = serde_json::to_string(request)?;
        json.push('\n');
        writer.write_all(json.as_bytes()).await?;
        writer.flush().await?;
        Ok(())
    }

    async fn read_event(&self) -> Result<ServerEvent> {
        let mut line = String::new();
        let mut reader = self.reader.lock().await;
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(DaemonDisconnected.into());
        }
        let event = serde_json::from_str(&line)
            .with_context(|| format!("failed to decode Jcode daemon event: {}", line.trim_end()))?;
        Ok(super::commands::unwrap_turn_event(event))
    }

    /// Swap in a fresh daemon connection while keeping the session's identity,
    /// request ids and UI state. Events buffered on the dead socket go with it.
    async fn replace_connection(&self, reader: ReadHalf, writer: WriteHalf) {
        let mut current_reader = self.reader.lock().await;
        let mut current_writer = self.writer.lock().await;
        *current_reader = BufReader::new(reader);
        *current_writer = writer;
    }
}

type AcpOutput = Box<dyn tokio::io::AsyncWrite + Send + Unpin>;

#[derive(Clone)]
struct AcpRuntime {
    /// ACP output channel: stdout in production, an in-memory pipe in tests.
    stdout: Arc<Mutex<AcpOutput>>,
    sessions: Arc<Mutex<HashMap<String, Arc<DaemonSession>>>>,
    profile: AcpProfile,
    provider_choice: ProviderChoice,
    model: Option<String>,
    provider_profile: Option<String>,
    /// Optional capabilities the client advertised in `initialize`.
    client_capabilities: Arc<std::sync::Mutex<AcpClientCapabilities>>,
    /// Dial this socket instead of the shared daemon, without spawning one.
    /// Lets tests stand in a daemon that restarts.
    socket_override: Option<PathBuf>,
}

impl AcpRuntime {
    fn new(
        profile: AcpProfile,
        provider_choice: ProviderChoice,
        model: Option<String>,
        provider_profile: Option<String>,
    ) -> Self {
        Self {
            stdout: Arc::new(Mutex::new(Box::new(tokio::io::stdout()))),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            profile,
            provider_choice,
            model,
            provider_profile,
            client_capabilities: Arc::default(),
            socket_override: None,
        }
    }

    async fn run(self) -> Result<()> {
        let stdin = tokio::io::stdin();
        let mut reader = BufReader::new(stdin);
        let mut line = String::new();

        loop {
            line.clear();
            let n = reader.read_line(&mut line).await?;
            if n == 0 {
                return Ok(());
            }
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
            if let Some(id) = message.id {
                self.write_error_value(
                    id,
                    JSONRPC_INVALID_REQUEST,
                    "JSON-RPC request missing method".to_string(),
                )
                .await?;
            }
            return Ok(());
        };

        match method {
            "initialize" => {
                *self
                    .client_capabilities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    AcpClientCapabilities::from_initialize_params(&message.params);
                if let Some(id) = message.id {
                    self.write_result(id, initialize_result(&message.params, self.profile))
                        .await?;
                }
            }
            "session/new" => self.handle_session_new(message).await?,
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
        let cwd = match cwd_from_params(&message.params) {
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
                self.register_session(session).await;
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
        let cwd = match cwd_from_params(&message.params) {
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

        match self
            .attach_existing_session(session_id.clone(), cwd, replay_history)
            .await
        {
            Ok(session) => {
                let state = session.ui_state.lock().await.clone();
                self.register_session(session).await;
                let mut result = json!({});
                insert_session_configuration(&mut result, &state);
                self.write_result(id, result).await?;
                self.write_available_commands(&session_id).await?;
            }
            Err(err) => {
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

    /// While a turn owns the reader, poke controls cannot be exchanged
    /// concurrently; queue them for replay when the turn finishes. The check
    /// sits inside the queue lock: a drain that has already seen an empty
    /// queue cannot leave a late enqueue behind. The queue is bounded and
    /// duplicate controls coalesce to the newest rpc id: repeated /poke spam
    /// should not replay into N back-to-back model turns. Returns true when
    /// the control was queued.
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
            let Some((old_id, _)) = queue.remove(position) else {
                return Ok(true);
            };
            queue.push_back((id, arg));
            drop(queue);
            // Resolve superseded requests immediately instead of replaying
            // them later: their intent is already covered by the newer
            // control, and a late reply would hit a timed-out request.
            self.write_error_value(
                old_id,
                JSONRPC_SERVER_ERROR,
                "poke superseded by a newer queued poke".to_string(),
            )
            .await?;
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
            self.write_error_value(
                id,
                JSONRPC_INVALID_PARAMS,
                format!("Unknown ACP session id: {session_id}"),
            )
            .await?;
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
            let foreground_session = session.clone();
            let foreground = foreground_session.foreground().await;
            let result = runtime
                .run_prompt(id.clone(), session, text, images, explicit_skill)
                .await;
            drop(foreground);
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
            // Only forward a cancel when an ACP prompt is in flight. An idle
            // daemon cancel can emit a stray interrupt that the next prompt
            // would otherwise misattribute to itself.
            if session.prompt_running.load(Ordering::SeqCst) {
                let _ = session.cancel_prompt().await;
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
        if let Some(session) = self.sessions.lock().await.remove(&session_id) {
            // The client closed this session: poke controls still awaiting
            // their daemon reply can never be delivered, so reject them.
            self.reject_pending_poke_replies(&session).await;
            session.idle.close();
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
                        // A fork must stay addressable by the id just returned. If the
                        // daemon attached a different (for example transient) session,
                        // the client would resume a conversation that never reached disk.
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
                        self.register_session(session).await;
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
            self.write_error_value(
                id,
                JSONRPC_INVALID_PARAMS,
                format!("Unknown ACP session id: {session_id}"),
            )
            .await?;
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
        let _foreground = session.foreground().await;

        // Model and effort changes are idempotent, so a dead connection is
        // reattached and the change retried. Any failure becomes a JSON-RPC
        // error rather than ending the ACP process.
        let apply_result = self
            .with_reconnect(&session, || {
                apply_config_option(&session, &config_id, &value)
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
                self.write_error_value(
                    id,
                    JSONRPC_SERVER_ERROR,
                    format!("Failed to set {config_id}: {err:#}"),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Compatibility entry points used by ACP hosts that implemented the
    /// pre-configOptions model and reasoning controls. Normalize them through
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

    /// Reattach `session` after its daemon connection dropped, for example
    /// because the shared daemon restarted. The daemon persists sessions
    /// across restarts, so this resubscribes to the same session id on a new
    /// socket, the way a TUI client reconnects, and swaps the socket in place.
    async fn reconnect_session(&self, session: &DaemonSession) -> Result<()> {
        let cwd = session
            .working_dir
            .clone()
            .context("ACP session has no working directory to reattach with")?;
        crate::logging::warn(&format!(
            "ACP: daemon connection lost for session {}; reattaching",
            session.session_id
        ));
        let (reader, writer) = self.connect_daemon().await?;
        let fresh = self
            .attach_existing_session_connected(
                session.session_id.clone(),
                cwd,
                false,
                reader,
                writer,
            )
            .await?;
        if fresh.session_id != session.session_id {
            anyhow::bail!(
                "daemon reattached session {} instead of {}",
                fresh.session_id,
                session.session_id
            );
        }
        let DaemonSession {
            reader,
            writer,
            ui_state,
            ..
        } = fresh;
        session
            .replace_connection(reader.into_inner().into_inner(), writer.into_inner())
            .await;
        // Keep the previous model state if the reattach did not report one.
        let fresh_state = ui_state.into_inner();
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
        Fut: Future<Output = Result<T>>,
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
            .send(&acp_subscription(subscribe_id, &cwd, None))
            .await?;
        wait_for_done(&session, subscribe_id).await?;
        let history = request_history(&session).await?;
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
        Ok(DaemonSession::new(
            session_id,
            session.reader.into_inner().into_inner(),
            session.writer.into_inner(),
            session.next_request_id.load(Ordering::Relaxed),
        )
        .with_ui_state(ui_state)
        .with_working_dir(cwd))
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
        let session = DaemonSession::new(String::new(), reader, writer, 2);
        let resume_id = 1;
        session
            .send(&acp_subscription(
                resume_id,
                &cwd,
                Some(target_session_id.clone()),
            ))
            .await?;

        let mut attached_id = target_session_id;
        let mut ui_state = SessionUiState::default();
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
                    ui_state = SessionUiState::from_history_fields(
                        provider_name,
                        provider_model,
                        available_models,
                        reasoning_effort,
                    );
                    if replay_history {
                        self.replay_history(&session_id, messages).await?;
                    }
                }
                ServerEvent::Done { id } if id == resume_id => break,
                ServerEvent::Error { id, message, .. } if id == resume_id => {
                    anyhow::bail!(message);
                }
                other => {
                    if self.profile.is_extended() {
                        self.write_jcode_extension_event(&attached_id, &other)
                            .await?;
                    }
                }
            }
        }

        Ok(DaemonSession::new(
            attached_id,
            session.reader.into_inner().into_inner(),
            session.writer.into_inner(),
            session.next_request_id.load(Ordering::Relaxed),
        )
        .with_ui_state(ui_state)
        .with_working_dir(cwd))
    }

    async fn replay_history(
        &self,
        session_id: &str,
        messages: Vec<crate::protocol::HistoryMessage>,
    ) -> Result<()> {
        for message in messages {
            let update_name = match message.role.as_str() {
                "user" => "user_message_chunk",
                "assistant" => "agent_message_chunk",
                _ => "agent_message_chunk",
            };
            self.write_notification(
                "session/update",
                json!({
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": update_name,
                        "content": {
                            "type": "text",
                            "text": message.content,
                        }
                    }
                }),
            )
            .await?;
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
                Ok(command) => {
                    self.with_reconnect(&session, || {
                        self.run_session_command(&session, command.clone())
                    })
                    .await
                }
                Err(err) => Err(err),
            };
            if let Err(err) = response {
                // A failed command still exits the turn: release the claim
                // taken for it, then settle queued poke controls, which were
                // promised a reply once the turn finished, instead of leaving
                // them pending for an unrelated later prompt.
                self.write_error_value(rpc_id.clone(), JSONRPC_SERVER_ERROR, format!("{err:#}"))
                    .await?;
                cleanup_prompt_state(&session).await;
                self.log_poke_drain_failure(
                    Box::pin(self.drain_queued_poke_commands(&session)).await,
                );
                return Ok(());
            }
            let Ok(response) = response else {
                unreachable!("the error arm returned above");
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
            // The claim taken for this command must go back before the
            // drain replays queued poke controls, or the session stays
            // "already processing a prompt" for every later request.
            cleanup_prompt_state(&session).await;
            let _ = Box::pin(self.drain_queued_poke_commands(&session)).await;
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
                self.log_poke_drain_failure(
                    Box::pin(self.drain_queued_poke_commands(&session)).await,
                );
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
                let _ = Box::pin(self.drain_queued_poke_commands(&session)).await;
                return Ok(());
            }
        }
        let active_skill = session.active_skill.lock().await.clone();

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
            reconcile_turn: None,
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
                cleanup_prompt_state(&session).await;
                self.write_result(rpc_id, prompt_response("cancelled", &TurnUsage::default()))
                    .await?;
                let _ = Box::pin(self.drain_queued_poke_commands(&session)).await;
                return Ok(());
            }
            Err(err) => {
                cleanup_prompt_state(&session).await;
                self.log_poke_drain_failure(
                    Box::pin(self.drain_queued_poke_commands(&session)).await,
                );
                return Err(err);
            }
        }

        self.stream_turn_until_done(&session, rpc_id, prompt_id, TurnOutcome::default())
            .await?;
        Ok(())
    }

    /// The shared event loop behind a streamed turn: relays daemon events to
    /// the ACP client until the turn completes, writing the terminal response
    /// for cancel and error outcomes. Caller must set `active_prompt_id`.
    async fn stream_turn_until_done(
        &self,
        session: &DaemonSession,
        rpc_id: Value,
        prompt_id: u64,
        initial_outcome: TurnOutcome,
    ) -> Result<()> {
        let mut mapper = self.event_mapper(session);
        let mut outcome = initial_outcome;
        let mut turn_usage = TurnUsage::new(self.profile);
        loop {
            // Controls queued while this turn streams take effect between
            // model turns: forward them now so their daemon reply routes back
            // through this same reader instead of waiting for the whole
            // continuation loop to finish.
            self.forward_queued_poke_controls_mid_stream(session).await;
            let event = match session.read_event().await {
                Ok(event) => event,
                Err(err) if is_daemon_disconnect(&err) => {
                    // The daemon took the prompt, then went away. Whether the
                    // turn ran or its user message was persisted is unknown,
                    // so never resend it. Reattach so the session keeps
                    // working, and let the client decide whether to resend.
                    let reattach = self.reconnect_session(session).await;
                    cleanup_prompt_state(session).await;
                    // The queued poke controls were promised a reply once the
                    // interrupted turn finished. It never will: settle them
                    // now so they cannot replay after unrelated later work.
                    // After a successful reattach they run against the fresh
                    // daemon; without one, the drain's dead-socket error
                    // still replies to each queued request.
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
                    cleanup_prompt_state(session).await;
                    // Non-disconnect failures end this turn for good too;
                    // queued controls get their reply from the drain instead
                    // of waiting for a turn that will never finish.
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
                ServerEvent::RuntimeCommandResult {
                    ref id,
                    ref data,
                    ref message,
                    ..
                } if self
                    .settle_mid_stream_poke_reply(session, *id, data.clone(), message.clone())
                    .await? => {}
                ServerEvent::Error {
                    id,
                    message,
                    retry_after_secs,
                } if id != prompt_id => {
                    let Some(rpc_id) = session.pending_poke_replies.lock().await.remove(&id) else {
                        continue;
                    };
                    let _ = retry_after_secs;
                    self.write_error_value(rpc_id, JSONRPC_SERVER_ERROR, message)
                        .await?;
                }
                ServerEvent::Done { id } if id == prompt_id => break,
                ServerEvent::Interrupted
                | ServerEvent::TurnStopped { .. }
                | ServerEvent::ProviderGuardrail { .. } => {}
                ServerEvent::Error { id, message, .. } if id == prompt_id => {
                    if session.cancel_requested.load(Ordering::SeqCst) {
                        // Cancellation-induced failures still complete as cancelled.
                        self.write_result(rpc_id, prompt_response("cancelled", &turn_usage))
                            .await?;
                        cleanup_prompt_state(session).await;
                        let _ = Box::pin(self.drain_queued_poke_commands(session)).await;
                        return Ok(());
                    }
                    self.write_error_value(rpc_id, JSONRPC_SERVER_ERROR, message)
                        .await?;
                    cleanup_prompt_state(session).await;
                    let _ = Box::pin(self.drain_queued_poke_commands(session)).await;
                    return Ok(());
                }
                ServerEvent::KvCacheRequest { .. } | ServerEvent::RetryRollback { .. } => {
                    if outcome.acked {
                        turn_usage.begin_call();
                    }
                }
                ServerEvent::MessageEnd { .. } => {
                    if outcome.acked {
                        turn_usage.message_end();
                    }
                }
                event @ ServerEvent::TokenUsage {
                    effective_budget, ..
                } => {
                    if !outcome.acked {
                        continue;
                    }
                    let (used, context_limit) = {
                        let state = session.ui_state.lock().await;
                        let Some(used) = turn_usage
                            .observe_snapshot(&event, state.provider_name.as_deref().unwrap_or(""))
                        else {
                            continue;
                        };
                        let limit = effective_budget
                            .filter(|n| *n > 0)
                            .map_or_else(|| state.context_limit(), |n| n as u64);
                        (used, limit)
                    };
                    self.write_notification(
                        "session/update",
                        json!({
                            "sessionId": session.session_id,
                            "update": {
                                "sessionUpdate": "usage_update",
                                "used": used,
                                "size": context_limit,
                            }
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
                    let updates = mapper.map_event_routed(other);
                    self.write_routed_updates(&session.session_id, updates)
                        .await?;
                }
            }
        }

        let stop_reason = outcome.stop_reason(session.cancel_requested.load(Ordering::SeqCst));
        self.write_result(rpc_id, prompt_response(stop_reason, &turn_usage))
            .await?;
        cleanup_prompt_state(session).await;
        let _ = Box::pin(self.drain_queued_poke_commands(session)).await;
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
                    })
                    .await?;
                wait_for_model_changed(session, id).await?;
                self.write_config_option_update(session).await?;
                let selected = session.ui_state.lock().await.model.clone().unwrap_or(model);
                Ok(format!("Switched model to `{selected}`."))
            }
            AcpSlashCommand::Models => {
                let event = request_model_catalog(session).await?;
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
                let available = available_efforts(&state);
                let current = effective_effort(&state, &available)
                    .or(state.reasoning_effort.as_deref())
                    .unwrap_or("provider default");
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
            // Intercepted by run_prompt before this generic path.
            AcpSlashCommand::Poke(_) => {
                anyhow::bail!("/poke is handled by the dedicated poke path")
            }
        }
    }

    /// `/poke [on|off|status|continue|pause]`: forwards the runtime command
    /// to the daemon, relays its reply, and, when the daemon launched a
    /// follow-up turn (`data["started"]`), streams that turn to the ACP client
    /// under the same request id instead of sending a new prompt.
    async fn run_poke_command(
        &self,
        rpc_id: Value,
        session: Arc<DaemonSession>,
        arg: Option<String>,
    ) -> Result<()> {
        let (prompt_id, data, message) =
            match self.exchange_poke_control_reconnecting(&session, arg).await {
                Ok(result) => result,
                Err(err) => {
                    self.write_error_value(rpc_id, JSONRPC_SERVER_ERROR, format!("{err:#}"))
                        .await?;
                    cleanup_prompt_state(&session).await;
                    let _ = self.drain_queued_poke_commands(&session).await;
                    return Ok(());
                }
            };

        self.write_notification(
            "session/update",
            json!({
                "sessionId": session.session_id,
                "update": agent_message_chunk(message),
            }),
        )
        .await?;

        if data.get("started").and_then(Value::as_bool) != Some(true) {
            self.write_result(rpc_id, prompt_response("end_turn", &TurnUsage::default()))
                .await?;
            cleanup_prompt_state(&session).await;
            let _ = self.drain_queued_poke_commands(&session).await;
            return Ok(());
        }

        self.settle_poke_followup(&session, rpc_id, prompt_id)
            .await?;
        Ok(())
    }

    /// The settle-drain in `stream_turn_until_done` runs on an error path:
    /// its own failures (e.g. the daemon connection died again mid-drain) are
    /// logged instead of propagating past the turn's original error.
    fn log_poke_drain_failure(&self, result: anyhow::Result<()>) {
        if let Err(err) = result {
            crate::logging::warn(&format!(
                "ACP: settling queued poke controls failed: {err:#}"
            ));
        }
    }

    /// Replays poke controls queued while a prompt owned the reader. Each
    /// entry gets its daemon reply and an ACP response; a queued bare `/poke`
    /// can start a turn, which is streamed like any other. `prompt_running`
    /// is CAS-claimed per entry and released by that entry's terminal path;
    /// a claim held by another prompt is never released here.
    async fn drain_queued_poke_commands(&self, session: &DaemonSession) -> Result<()> {
        loop {
            let entry = {
                let mut queue = session.queued_poke_commands.lock().await;
                queue.pop_front()
            };
            let Some((rpc_id, arg)) = entry else {
                return Ok(());
            };
            if session
                .prompt_running
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                let mut queue = session.queued_poke_commands.lock().await;
                queue.push_front((rpc_id, arg));
                return Ok(());
            }
            match self.exchange_poke_control_reconnecting(session, arg).await {
                Ok((prompt_id, data, message)) => {
                    self.write_notification(
                        "session/update",
                        json!({
                            "sessionId": session.session_id,
                            "update": agent_message_chunk(message),
                        }),
                    )
                    .await?;
                    if data.get("started").and_then(Value::as_bool) == Some(true) {
                        self.settle_poke_followup(session, rpc_id, prompt_id)
                            .await?;
                    } else {
                        self.write_result(
                            rpc_id,
                            prompt_response("end_turn", &TurnUsage::default()),
                        )
                        .await?;
                        cleanup_prompt_state(session).await;
                    }
                }
                Err(err) => {
                    self.write_error_value(rpc_id, JSONRPC_SERVER_ERROR, format!("{err:#}"))
                        .await?;
                    cleanup_prompt_state(session).await;
                }
            }
        }
    }

    /// While a turn streams, queued poke controls must not wait for the whole
    /// continuation loop to finish: `/poke off`, `/pause`, and `/status` are
    /// cheap, do not start turns, and the user needs them to take effect
    /// between model turns. Forward each queued control to the daemon under
    /// its own request id and remember the ACP rpc id; the streaming reader
    /// then routes the daemon's reply to the client as soon as it arrives.
    /// The daemon refuses to dispatch a second turn while busy, so nothing
    /// here competes with the running one.
    async fn forward_queued_poke_controls_mid_stream(&self, session: &DaemonSession) {
        loop {
            let entry = {
                let mut queue = session.queued_poke_commands.lock().await;
                queue.pop_front()
            };
            let Some((rpc_id, arg)) = entry else {
                return;
            };
            let args = arg.into_iter().collect::<Vec<_>>();
            let id = session.next_id();
            let request = Request::RuntimeCommand {
                id,
                command: "poke".to_string(),
                args,
            };
            let send = async {
                let mut writer = session.writer.lock().await;
                DaemonSession::write_request(&mut writer, &request).await
            };
            if let Err(err) = send.await {
                crate::logging::warn(&format!(
                    "ACP: forwarding a queued poke control mid-stream failed: {err:#}"
                ));
                let _ = self
                    .write_error_value(rpc_id, JSONRPC_SERVER_ERROR, format!("{err:#}"))
                    .await;
                continue;
            }
            session.pending_poke_replies.lock().await.insert(id, rpc_id);
        }
    }

    /// Route a daemon reply for a poke control forwarded mid-stream. Returns
    /// true when the event belonged to such a control.
    async fn settle_mid_stream_poke_reply(
        &self,
        session: &DaemonSession,
        id: u64,
        data: Value,
        message: String,
    ) -> Result<bool> {
        let Some(rpc_id) = session.pending_poke_replies.lock().await.remove(&id) else {
            return Ok(false);
        };
        self.write_notification(
            "session/update",
            json!({
                "sessionId": session.session_id,
                "update": agent_message_chunk(message),
            }),
        )
        .await?;
        self.write_result(rpc_id, prompt_response("end_turn", &TurnUsage::default()))
            .await?;
        let _ = data;
        Ok(true)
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

    async fn write_jcode_extension_event(
        &self,
        session_id: &str,
        event: &ServerEvent,
    ) -> Result<()> {
        self.write_notification(
            "_jcode/server_event",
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
}

/// The one subscription every ACP daemon connection sends: new sessions,
/// `session/load`/`session/resume`, forks, and reattaches after a daemon
/// restart. The daemon resets connection capabilities per socket, so each
/// connection must re-advertise them. ACP hosts cannot run the TUI's
/// client-side account countdown, so ACP always delegates usage/rate-limit
/// account failover to the daemon (`supports_server_failover`), which applies
/// the configured pool rules and retries the same turn.
fn acp_subscription(id: u64, cwd: &std::path::Path, target_session_id: Option<String>) -> Request {
    Request::Subscribe {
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
        require_live: false,
        relay_handoff: None,
        client_instance_id: Some("acp".to_string()),
        client_has_local_history: false,
        history_base: None,
        allow_session_takeover: false,
        terminal_env: crate::terminal_launch::snapshot_client_terminal_env(),
        client_name: None,
    }
}

/// Apply one `session/set_config_option` change on the daemon.
async fn apply_config_option(session: &DaemonSession, config_id: &str, value: &str) -> Result<()> {
    let request_id = session.next_id();
    match config_id {
        CONFIG_ID_MODEL => {
            session
                .send(&Request::SetModel {
                    id: request_id,
                    model: value.to_string(),
                })
                .await?;
            wait_for_model_changed(session, request_id).await
        }
        CONFIG_ID_EFFORT => {
            session
                .send(&Request::SetReasoningEffort {
                    id: request_id,
                    effort: value.to_string(),
                    target_session_id: None,
                })
                .await?;
            wait_for_effort_changed(session, request_id).await
        }
        other => Err(anyhow::anyhow!("Unknown config option id: {other}")),
    }
}

async fn cleanup_prompt_state(session: &DaemonSession) {
    {
        let mut active = session.active_prompt_id.lock().await;
        *active = None;
    }
    session.cancel_requested.store(false, Ordering::SeqCst);
    session.prompt_running.store(false, Ordering::SeqCst);
}

async fn wait_for_done(session: &DaemonSession, request_id: u64) -> Result<()> {
    loop {
        match session.read_event().await? {
            ServerEvent::Ack { .. } => {}
            ServerEvent::Done { id } if id == request_id => return Ok(()),
            ServerEvent::Error { id, message, .. } if id == request_id => anyhow::bail!(message),
            other => {
                crate::logging::warn(&format!("ACP wait_for_done dropped event: {other:?}"));
            }
        }
    }
}

async fn request_history(session: &DaemonSession) -> Result<ServerEvent> {
    let id = session.next_id();
    session.send(&Request::GetHistory { id }).await?;
    loop {
        match session.read_event().await? {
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

async fn request_model_catalog(session: &DaemonSession) -> Result<ServerEvent> {
    let id = session.next_id();
    session
        .send(&Request::GetModelCatalog {
            id,
            subscribe_usage_updates: false,
        })
        .await?;
    loop {
        match session.read_event().await? {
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

mod session_configuration;
use session_configuration::*;

async fn wait_for_model_changed(session: &DaemonSession, request_id: u64) -> Result<()> {
    loop {
        match session.read_event().await? {
            ServerEvent::Ack { .. } => {}
            ServerEvent::ModelChanged {
                id,
                model,
                provider_name,
                error,
                reasoning_effort,
                ..
            } if id == request_id => {
                if let Some(error) = error {
                    anyhow::bail!(error);
                }
                session.ui_state.lock().await.apply_model_changed(
                    model,
                    provider_name,
                    reasoning_effort,
                );
                return Ok(());
            }
            ServerEvent::Error { id, message, .. } if id == request_id => {
                anyhow::bail!(message)
            }
            _ => {}
        }
    }
}

async fn wait_for_effort_changed(session: &DaemonSession, request_id: u64) -> Result<()> {
    loop {
        match session.read_event().await? {
            ServerEvent::Ack { .. } => {}
            ServerEvent::ReasoningEffortChanged {
                id,
                effort,
                model,
                error,
            } if id == request_id => {
                if let Some(error) = error {
                    anyhow::bail!(error);
                }
                let mut state = session.ui_state.lock().await;
                state.reasoning_effort = effort;
                if let Some(model) = model {
                    state.model = Some(model);
                }
                return Ok(());
            }
            ServerEvent::Error { id, message, .. } if id == request_id => {
                anyhow::bail!(message)
            }
            _ => {}
        }
    }
}

struct EventMapper {
    session_id: String,
    profile: AcpProfile,
    client: AcpClientCapabilities,
    /// Cross-prompt session state, shared with the idle drain.
    activity: Arc<std::sync::Mutex<SessionActivity>>,
    current_tool_id: Option<String>,
    tool_inputs: HashMap<String, String>,
    /// Last content sent per tool call, so later images keep its text.
    tool_contents: HashMap<String, Vec<Value>>,
}

mod event_mapper;
mod idle_drain;
mod poke;
use idle_drain::*;
mod notices;
mod subagents;
use subagents::*;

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

fn initialize_result(params: &Value, profile: AcpProfile) -> Value {
    // We only speak exactly ACP_PROTOCOL_VERSION; the response pins to our
    // version regardless of the `protocolVersion` the client requested.
    let _ = params;
    let protocol_version = ACP_PROTOCOL_VERSION;
    let mut agent_capabilities = json!({
        "loadSession": true,
        "promptCapabilities": {
            "image": true,
            "audio": false,
            "embeddedContext": true,
        },
        "mcpCapabilities": {
            "http": false,
            "sse": false,
        },
        "sessionCapabilities": {
            "close": {},
            "fork": {},
            "resume": {},
        }
    });

    if profile.is_extended()
        && let Some(object) = agent_capabilities.as_object_mut()
    {
        object.insert(
            "_meta".to_string(),
            json!({
                "jcode": {
                    "profile": profile.as_str(),
                    "extensions": ["raw_server_event"]
                }
            }),
        );
    }

    json!({
        "protocolVersion": protocol_version,
        "agentCapabilities": agent_capabilities,
        "agentInfo": {
            "name": "jcode",
            "title": "Jcode",
            "version": jcode_build_meta::pkg_version(),
        },
        "authMethods": [],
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

#[derive(Clone, Debug, PartialEq, Eq)]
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
mod subagent_tests;

#[cfg(test)]
mod notice_tests;
