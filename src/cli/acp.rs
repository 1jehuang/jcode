//! Purpose: Host the ACP stdio input pump and compose focused protocol lifecycle modules.
//! Invariants: ACP input remains available while prompts and control requests execute.
//! Outbound module/file tree:
//! src/cli/acp.rs
//! ├── src/cli/acp/control.rs
//! ├── src/cli/acp/dispatch.rs
//! ├── src/cli/acp/session_wire.rs
//! └── external: tokio [runtime]
use super::provider_init::ProviderChoice;
use crate::protocol::{Request, ServerEvent};
use crate::transport::{ReadHalf, WriteHalf};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

mod control;
mod control_routes;
use control_routes::*;
mod config_endpoints;
mod session_endpoints;
mod session_wire;
use config_endpoints::compatibility_option_value;
mod builtins;
mod client_requests;
use client_requests::ClientRpc;
mod daemon_events;
mod prompt_execution;
mod session_catalog;
mod subscriptions;
use builtins::*;
mod model_state;
use model_state::apply_model_catalog;
mod turn_state;
use turn_state::*;
mod event_mapper;
mod jcode_ext;
use event_mapper::EventMapper;
pub(crate) use event_mapper::tool_kind;
mod output;
mod permission;
#[path = "acp/dispatch.rs"]
mod rpc_dispatch;
use rpc_dispatch::initialize_result;
mod session_configuration;
use session_configuration::*;
#[path = "acp_parameter_validation.rs"]
mod parameter_validation;
use parameter_validation::*;
#[path = "acp_prompt_content.rs"]
mod prompt_content;
use prompt_content::*;

const ACP_PROTOCOL_VERSION: u64 = 1;

/// ACP `mcpServers` converted to Claude Code `mcpServers` entries by name.
type AcpMcpServers = std::collections::BTreeMap<String, Value>;

/// Variables an ACP host (T3 Code) puts in this process's environment for the
/// agent's tools: its thread id and an MCP fallback reachable from the shell.
fn is_host_tool_env_key(key: &str) -> bool {
    key.starts_with("T3_") || key.starts_with("T3CODE_")
}

fn host_tool_env() -> HashMap<String, String> {
    std::env::vars()
        .filter(|(key, _)| is_host_tool_env_key(key))
        .collect()
}

/// Hand the host's tool env to this daemon session only (the session env
/// overlay reaches shell tools and the Claude Code child, never the daemon).
/// Best effort: the session works without it.
async fn apply_host_tool_env(session: &DaemonSession) {
    let env = host_tool_env();
    if env.is_empty() {
        return;
    }
    let id = session.next_id();
    let result = match session.send(&Request::SetSessionEnv { id, env }).await {
        Ok(()) => wait_for_done(session, id).await,
        Err(err) => Err(err),
    };
    if let Err(err) = result {
        crate::logging::warn(&format!("ACP: could not forward host tool env: {err:#}"));
    }
}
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
            serde_json::from_str(line).map_err(|e| (JSONRPC_PARSE_ERROR, e.to_string()))?;
        let object = value.as_object().ok_or_else(|| {
            (
                JSONRPC_INVALID_REQUEST,
                "JSON-RPC message must be an object".into(),
            )
        })?;
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err((
                JSONRPC_INVALID_REQUEST,
                "JSON-RPC message must include jsonrpc=\"2.0\"".into(),
            ));
        }
        Ok(Self {
            id: object.get("id").cloned(),
            method: object
                .get("method")
                .and_then(Value::as_str)
                .map(str::to_owned),
            params: object.get("params").cloned().unwrap_or(Value::Null),
        })
    }
}
struct DaemonSession {
    session_id: String,
    reader: Mutex<BufReader<ReadHalf>>,
    wire_frame: Mutex<Vec<u8>>,
    writer: Mutex<WriteHalf>,
    next_request_id: AtomicU64,
    active_prompt_id: std::sync::Mutex<Option<u64>>,
    deferred: std::sync::Mutex<std::collections::VecDeque<ServerEvent>>,
    control_owner: Mutex<()>,
    cancel_notify: tokio::sync::Notify,
    control_timeout: std::time::Duration,
    prompt_running: AtomicBool,
    cancel_requested: AtomicBool,
    ui_state: Mutex<SessionUiState>,
    working_dir: Option<PathBuf>,
    active_skill: Mutex<Option<String>>,
    /// Wakes the between-turn reader when a request needs the daemon reply or a prompt ends.
    reader_handoff: tokio::sync::Notify,
    /// Held by the between-turn reader while it reads; see `daemon_events`.
    idle_reader: Mutex<()>,
    /// Tools the user allowed for the rest of this session.
    always_allowed: std::sync::Mutex<std::collections::HashSet<String>>,
    /// The running prompt waits behind a turn the daemon started itself.
    prompt_queued: AtomicBool,
    /// The last daemon turn a prompt here started, until its end is seen.
    own_turn: std::sync::Mutex<Option<u64>>,
    /// The full model catalog asked for after a names-only update, and when.
    catalog_fetch: std::sync::Mutex<Option<(u64, tokio::time::Instant)>>,
    ext: jcode_ext::SessionExt,
    /// The `mcpServers` the client attached with, kept to reattach after a daemon restart.
    mcp_servers: AcpMcpServers,
}
#[derive(Clone, Debug, Default)]
struct SessionUiState {
    provider_name: Option<String>,
    model: Option<String>,
    available_models: Vec<String>,
    available_model_routes: Vec<crate::provider::ModelRoute>,
    selected_route: Option<crate::provider::RouteSelection>,
    reasoning_effort: Option<String>,
    /// The daemon's planning mode: the ACP `plan` session mode.
    planning_mode: bool,
}
#[derive(Clone)]
struct AcpRuntime {
    stdout: Arc<Mutex<Box<dyn tokio::io::AsyncWrite + Unpin + Send>>>,
    sessions: Arc<Mutex<HashMap<String, Arc<DaemonSession>>>>,
    profile: AcpProfile,
    provider_choice: ProviderChoice,
    model: Option<String>,
    provider_profile: Option<String>,
    client: Arc<ClientRpc>,
    /// `_jcode/*` extensions the client opted into at `initialize`.
    jcode_ext: Arc<std::sync::OnceLock<Vec<String>>>,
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
            client: Arc::default(),
            jcode_ext: Arc::default(),
        }
    }
    async fn run(self) -> Result<()> {
        let mut reader = BufReader::new(tokio::io::stdin());
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 {
                // Open permission and ask_user requests end as rejected or dismissed.
                self.client.disconnect();
                return Ok(());
            }
            if line.trim().is_empty() || self.route_client_response(&line) {
                continue;
            }
            let message = match JsonRpcMessage::parse(&line) {
                Ok(value) => value,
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
}
pub(crate) async fn run_acp_command(
    provider_choice: ProviderChoice,
    model: Option<String>,
    provider_profile: Option<String>,
    explicit_tool_profile: bool,
) -> Result<()> {
    crate::env::set_var("JCODE_NON_INTERACTIVE", "1");
    let config = crate::config::config().acp.clone();
    if !explicit_tool_profile {
        crate::env::set_var("JCODE_TOOL_PROFILE", config.tool_profile.trim());
        crate::config::invalidate_config_cache();
    }
    AcpRuntime::new(
        AcpProfile::parse(&config.profile),
        provider_choice,
        model,
        provider_profile,
    )
    .run()
    .await
}
#[cfg(test)]
mod client_feature_tests;
#[cfg(test)]
mod control_dispatch_tests;
#[cfg(test)]
mod control_edge_tests;
#[cfg(test)]
mod control_tests;
#[cfg(test)]
mod event_mapper_tests;
#[cfg(test)]
mod jcode_ext_tests;
#[cfg(test)]
mod mode_permission_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod turn_envelope_tests;
