//! Purpose: Own MCP connection transports and correlate shared requests with server replies.
//! Invariants: MCP children receive the effective filtered environment and process cleanup remains owned by the client backend.
//! Outbound module/file tree:
//! crates/jcode-base/src/mcp/client.rs
//! ├── crates/jcode-base/src/bus.rs
//! ├── crates/jcode-base/src/inherited_children.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/mcp/child_env.rs
//! ├── crates/jcode-base/src/mcp/process_isolation_tests.rs
//! ├── crates/jcode-base/src/mcp/protocol.rs
//! ├── crates/jcode-base/src/mcp/remote.rs
//! ├── external: anyhow [runtime]
//! ├── external: libc [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: std [runtime]
//! ├── external: tempfile [test]
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/mcp/client.rs
//! └── crates/jcode-base/src/mcp/process_isolation_tests.rs

#[path = "child_env.rs"]
mod child_env;
#[cfg(test)]
use child_env::is_sensitive_inherited_env_key;
use child_env::mcp_child_env;

use super::protocol::*;
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

/// Shared communication handle for an MCP server.
/// Multiple sessions can hold clones of this and send concurrent requests.
/// Request/response correlation by ID ensures no interference.
#[derive(Clone)]
pub struct McpHandle {
    pub(crate) name: String,
    request_id: Arc<AtomicU64>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<JsonRpcResponse>>>>,
    /// Set by the reader on stdout EOF: no reply can arrive, so requests fail fast.
    closed: Arc<AtomicBool>,
    writer_tx: mpsc::Sender<String>,
    server_info: Arc<std::sync::RwLock<Option<ServerInfo>>>,
    instructions: Arc<std::sync::RwLock<Option<String>>>,
    capabilities: Arc<std::sync::RwLock<ServerCapabilities>>,
    tools: Arc<std::sync::RwLock<Vec<McpToolDef>>>,
    /// Reply timeout applied to every request on this server.
    request_timeout: std::time::Duration,
    channel_route: Arc<std::sync::Mutex<ChannelRoute>>,
}

/// Where `notifications/claude/channel` messages go. Messages that arrive
/// before the owning session is known wait in `pending`.
#[derive(Default)]
struct ChannelRoute {
    owner: Option<String>,
    pending: Vec<String>,
}

const CLAUDE_CHANNEL_METHOD: &str = "notifications/claude/channel";

fn publish_channel_message(session_id: &str, notification: String) {
    crate::bus::Bus::global().publish(crate::bus::BusEvent::PeerMessageReceived(
        crate::bus::PeerMessageReceived {
            session_id: session_id.to_string(),
            notification,
        },
    ));
}

/// Render a channel push the way Claude Code shows it to the model, so server
/// instructions that refer to `<channel source=...>` blocks still apply.
fn format_channel_message(server: &str, params: Option<&Value>) -> String {
    let attr = |value: &str| value.replace('&', "&amp;").replace('"', "&quot;");
    let mut tag = format!("<channel source=\"{}\"", attr(server));
    if let Some(meta) = params
        .and_then(|p| p.get("meta"))
        .and_then(Value::as_object)
    {
        for (key, value) in meta {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string);
            tag.push_str(&format!(" {}=\"{}\"", attr(key), attr(&value)));
        }
    }
    let content = params
        .and_then(|p| p.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    format!("{tag}>\n{content}\n</channel>")
}

fn handle_server_notification(
    server: &str,
    line: &str,
    capabilities: &std::sync::RwLock<ServerCapabilities>,
    route: &std::sync::Mutex<ChannelRoute>,
) {
    let Ok(message) = serde_json::from_str::<Value>(line) else {
        return;
    };
    if message.get("method").and_then(Value::as_str) != Some(CLAUDE_CHANNEL_METHOD) {
        return;
    }
    if !capabilities
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_channel_server()
    {
        crate::logging::warn(&format!(
            "MCP [{server}]: ignoring channel message from a server that did not declare {CLAUDE_CHANNEL_CAPABILITY}"
        ));
        return;
    }
    let notification = format_channel_message(server, message.get("params"));
    let mut route = route
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match route.owner.clone() {
        Some(owner) => publish_channel_message(&owner, notification),
        None => route.pending.push(notification),
    }
}

/// Removes waiters on timeout, send failure and cancellation of the caller.
struct PendingRequest {
    id: u64,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<JsonRpcResponse>>>>,
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.pending.try_lock() {
            pending.remove(&self.id);
        } else if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let pending = Arc::clone(&self.pending);
            let id = self.id;
            runtime.spawn(async move {
                pending.lock().await.remove(&id);
            });
        }
    }
}

/// Default reply timeout when a server config does not set `timeout_secs`.
pub const DEFAULT_MCP_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// A separate budget for the complete remote connection, including OAuth refresh.
const REMOTE_MCP_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Resolve the per-request reply timeout for a server config.
pub fn request_timeout_for(config: &McpServerConfig) -> std::time::Duration {
    config
        .timeout_secs
        .filter(|secs| *secs > 0)
        .map(std::time::Duration::from_secs)
        .unwrap_or(DEFAULT_MCP_REQUEST_TIMEOUT)
}

impl McpHandle {
    /// Send a request and wait for response
    pub async fn request(&self, method: &str, params: Option<Value>) -> Result<JsonRpcResponse> {
        let id = self.request_id.fetch_add(1, Ordering::SeqCst);
        let request = JsonRpcRequest::new(id, method, params);

        let msg = serde_json::to_string(&request)? + "\n";
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().await;
            if self.closed.load(Ordering::SeqCst) {
                anyhow::bail!("MCP server '{}' exited (connection closed)", self.name);
            }
            pending.insert(id, tx);
        }
        let _cleanup = PendingRequest {
            id,
            pending: Arc::clone(&self.pending),
        };
        // Include channel backpressure in the deadline, not just the reply.
        let response = tokio::time::timeout(self.request_timeout, async {
            self.writer_tx.send(msg).await.context("Failed to send request")?;
            rx.await.with_context(|| format!("MCP server '{}' exited (connection closed)", self.name))
        })
        .await
        .with_context(|| format!(
            "Request timeout after {}s (raise `timeout_secs` for MCP server '{}' if its tools legitimately run longer)",
            self.request_timeout.as_secs(), self.name
        ))??;

        if let Some(err) = &response.error {
            anyhow::bail!("MCP error {}: {}", err.code, err.message);
        }

        Ok(response)
    }

    /// Call a tool
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<ToolCallResult> {
        let arguments = if arguments.is_null() {
            Value::Object(serde_json::Map::new())
        } else {
            arguments
        };
        let params = ToolCallParams {
            name: name.to_string(),
            arguments,
        };

        let response = self
            .request("tools/call", Some(serde_json::to_value(params)?))
            .await?;

        let result = response.result.context("No result from tool call")?;
        let tool_result: ToolCallResult = serde_json::from_value(result)?;

        Ok(tool_result)
    }

    /// Whether the transport can no longer deliver replies. Closed handles
    /// must be replaced by a fresh connection, never used to replay a call.
    /// Whether the server declared the `claude/channel` capability.
    pub fn is_channel_server(&self) -> bool {
        self.capabilities
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_channel_server()
    }

    /// Route this server's channel messages to `session_id`, flushing any
    /// that arrived before the owner was known.
    pub fn set_channel_owner(&self, session_id: &str) {
        let mut route = self
            .channel_route
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        route.owner = Some(session_id.to_string());
        for notification in route.pending.drain(..) {
            publish_channel_message(session_id, notification);
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst) || self.writer_tx.is_closed()
    }

    /// Get the server name
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Get server info
    pub fn server_info(&self) -> Option<ServerInfo> {
        self.server_info
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Instructions from the server's `initialize` result, if any.
    pub fn instructions(&self) -> Option<String> {
        self.instructions
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Get available tools
    pub fn tools(&self) -> Vec<McpToolDef> {
        self.tools
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Refresh the list of available tools
    pub async fn refresh_tools(&self) -> Result<()> {
        // Follow `nextCursor` so servers that paginate expose every tool. A
        // server that cycles cursors or never ends is cut off, not followed.
        const MAX_PAGES: usize = 100;
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..MAX_PAGES {
            let params = cursor
                .as_ref()
                .map(|cursor| serde_json::json!({ "cursor": cursor }));
            let response = self.request("tools/list", params).await?;
            let Some(result) = response.result else {
                break;
            };
            let page: ToolsListResult = serde_json::from_value(result)?;
            tools.extend(page.tools);
            match page.next_cursor {
                Some(next) if seen.insert(next.clone()) => cursor = Some(next),
                _ => break,
            }
        }
        *self
            .tools
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = tools;

        Ok(())
    }
}

/// MCP Client - owns the child process and provides shared handles.
/// Only one McpClient exists per MCP server process, but many McpHandle
/// clones can be distributed to different sessions.
pub struct McpClient {
    handle: McpHandle,
    backend: Backend,
}

/// What actually carries the JSON-RPC messages for a client.
enum Backend {
    /// Local child process speaking newline-delimited JSON over stdio.
    Stdio(Child),
    /// Remote server over Streamable HTTP or legacy SSE.
    Remote(super::remote::RemoteConnection),
}

impl McpClient {
    /// Connect to an MCP server, inheriting the current process working directory
    pub async fn connect(name: String, config: &McpServerConfig) -> Result<Self> {
        Self::connect_in_dir(name, config, None).await
    }

    /// Connect to an MCP server, optionally running it in `working_dir`.
    ///
    /// The working directory is only applied when it exists; otherwise the
    /// subprocess falls back to inheriting the current process cwd (issue #557).
    pub async fn connect_in_dir(
        name: String,
        config: &McpServerConfig,
        working_dir: Option<&std::path::Path>,
    ) -> Result<Self> {
        if let Some(transport) = config.remote_transport() {
            return Self::connect_remote(name, config, transport).await;
        }
        let working_dir = working_dir.filter(|dir| dir.is_dir());
        crate::logging::info(&format!(
            "MCP: Connecting to '{}' ({} {:?}) cwd={:?}",
            name, config.command, config.args, working_dir
        ));

        // Credentials must be opted into an MCP server explicitly through its
        // config. The long-lived jcode daemon contains provider credentials in
        // its process environment, and blindly inheriting them exposes those
        // credentials to every configured MCP executable (issue #771).
        let inherited: HashMap<String, String> = std::env::vars().collect();
        let mut env = mcp_child_env(inherited, &config.env);
        let interactive = INTERACTIVE_CONNECT.try_with(|v| *v).unwrap_or(false);
        if !interactive {
            suppress_browser_launch(&mut env, &config.env);
        }

        let mut command = Command::new(&config.command);
        if !interactive {
            command.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
        }
        command
            .args(&config.args)
            .env_clear()
            .envs(&env)
            .env(crate::inherited_children::MCP_CHILD_MARKER_ENV, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Own process group so shutdown also stops `npx` wrapper descendants
        // (node), which otherwise outlive the wrapper and keep running.
        #[cfg(unix)]
        command.process_group(0);
        if let Some(dir) = working_dir {
            command.current_dir(dir);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("Failed to spawn MCP server: {}", config.command))?;

        let stdin = child.stdin.take().context("No stdin")?;
        let stdout = child.stdout.take().context("No stdout")?;
        let stderr = child.stderr.take().context("No stderr")?;

        // Spawn stderr reader
        let server_name = name.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            crate::logging::warn(&format!(
                                "MCP [{}] stderr: {}",
                                server_name, trimmed
                            ));
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        // Setup channels
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<JsonRpcResponse>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (writer_tx, mut writer_rx) = mpsc::channel::<String>(32);

        // Spawn writer task
        let mut stdin = stdin;
        tokio::spawn(async move {
            while let Some(msg) = writer_rx.recv().await {
                if stdin.write_all(msg.as_bytes()).await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
                    break;
                }
            }
        });

        // Spawn reader task
        let capabilities = Arc::new(std::sync::RwLock::new(ServerCapabilities::default()));
        let channel_route = Arc::new(std::sync::Mutex::new(ChannelRoute::default()));
        let reader_capabilities = Arc::clone(&capabilities);
        let reader_route = Arc::clone(&channel_route);
        let pending_clone = Arc::clone(&pending);
        let closed = Arc::new(AtomicBool::new(false));
        let closed_clone = Arc::clone(&closed);
        let reader_name = name.clone();
        let mut reader = BufReader::new(stdout);
        tokio::spawn(async move {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) => {
                        crate::logging::debug(&format!("MCP [{}]: stdout EOF", reader_name));
                        break;
                    }
                    Ok(_) => {
                        if let Ok(response) = serde_json::from_str::<JsonRpcResponse>(&line) {
                            if let Some(id) = response.id {
                                let mut pending = pending_clone.lock().await;
                                if let Some(tx) = pending.remove(&id) {
                                    let _ = tx.send(response);
                                }
                            } else {
                                handle_server_notification(
                                    &reader_name,
                                    &line,
                                    &reader_capabilities,
                                    &reader_route,
                                );
                            }
                        } else {
                            let trimmed = line.trim();
                            if !trimmed.is_empty() {
                                crate::logging::debug(&format!(
                                    "MCP [{}] non-JSON output: {}",
                                    reader_name, trimmed
                                ));
                            }
                        }
                    }
                    Err(e) => {
                        crate::logging::warn(&format!("MCP [{}] read error: {}", reader_name, e));
                        break;
                    }
                }
            }
            // Server can never reply now: drop in-flight senders, fail later requests fast.
            let mut pending = pending_clone.lock().await;
            closed_clone.store(true, Ordering::SeqCst);
            pending.clear();
        });

        let handle = McpHandle {
            name: name.clone(),
            request_id: Arc::new(AtomicU64::new(1)),
            pending,
            closed,
            writer_tx,
            server_info: Arc::new(std::sync::RwLock::new(None)),
            instructions: Arc::new(std::sync::RwLock::new(None)),
            capabilities,
            tools: Arc::new(std::sync::RwLock::new(Vec::new())),
            request_timeout: request_timeout_for(config),
            channel_route,
        };

        let mut client = Self {
            handle,
            backend: Backend::Stdio(child),
        };

        client
            .initialize()
            .await
            .with_context(|| format!("MCP server '{}' failed to initialize", name))?;

        client
            .handle
            .refresh_tools()
            .await
            .with_context(|| format!("MCP server '{}' failed to list tools", name))?;

        crate::logging::info(&format!(
            "MCP: Connected to '{}' with {} tools",
            name,
            client.handle.tools().len()
        ));

        Ok(client)
    }

    fn new_handle(
        name: &str,
        config: &McpServerConfig,
        pending: Arc<Mutex<HashMap<u64, oneshot::Sender<JsonRpcResponse>>>>,
        closed: Arc<AtomicBool>,
        writer_tx: mpsc::Sender<String>,
    ) -> McpHandle {
        McpHandle {
            name: name.to_string(),
            request_id: Arc::new(AtomicU64::new(1)),
            pending,
            closed,
            writer_tx,
            server_info: Arc::new(std::sync::RwLock::new(None)),
            instructions: Arc::new(std::sync::RwLock::new(None)),
            capabilities: Arc::new(std::sync::RwLock::new(ServerCapabilities::default())),
            tools: Arc::new(std::sync::RwLock::new(Vec::new())),
            request_timeout: request_timeout_for(config),
            channel_route: Arc::default(),
        }
    }

    /// Bound discovery, authentication refresh, initialization, fallback and
    /// tool listing together. `timeout_secs` can extend legitimate tool calls,
    /// but must not turn connecting to a remote server into an indefinite wait.
    async fn connect_remote(
        name: String,
        config: &McpServerConfig,
        transport: RemoteTransport,
    ) -> Result<Self> {
        tokio::time::timeout(
            REMOTE_MCP_HANDSHAKE_TIMEOUT,
            Self::connect_remote_handshake(&name, config, transport),
        )
        .await
        .with_context(|| format!("MCP server '{name}' connection timed out after 30s"))?
    }

    /// Connect to a remote (Streamable HTTP or legacy SSE) MCP server. A
    /// Streamable HTTP endpoint that rejects `initialize` with 400/404/405 is
    /// retried once as legacy SSE, mirroring the spec's backwards-compat rule.
    async fn connect_remote_handshake(
        name: &str,
        config: &McpServerConfig,
        transport: RemoteTransport,
    ) -> Result<Self> {
        crate::logging::info(&format!(
            "MCP: Connecting to '{}' ({})",
            name,
            config.display_target()
        ));
        match Self::connect_remote_once(name, config, transport).await {
            Ok(client) => Ok(client),
            Err((err, wants_sse)) if wants_sse && transport == RemoteTransport::StreamableHttp => {
                crate::logging::info(&format!(
                    "MCP: '{}' rejected Streamable HTTP ({:#}); retrying as legacy SSE",
                    name, err
                ));
                Self::connect_remote_once(name, config, RemoteTransport::LegacySse)
                    .await
                    .map_err(|(sse_err, _)| {
                        sse_err.context(format!(
                            "MCP server '{name}' failed over both Streamable HTTP ({err:#}) and SSE"
                        ))
                    })
            }
            Err((err, _)) => Err(err),
        }
    }

    async fn connect_remote_once(
        name: &str,
        config: &McpServerConfig,
        transport: RemoteTransport,
    ) -> std::result::Result<Self, (anyhow::Error, bool)> {
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<JsonRpcResponse>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (writer_tx, writer_rx) = mpsc::channel::<String>(32);
        let connection = super::remote::start(
            name,
            config,
            transport,
            writer_rx,
            Arc::clone(&pending),
            Arc::clone(&closed),
        )
        .await
        .map_err(|err| (err, false))?;

        let handle = Self::new_handle(name, config, pending, closed, writer_tx);
        let mut client = Self {
            handle,
            backend: Backend::Remote(connection),
        };

        if let Err(err) = client.initialize().await {
            let wants_sse = matches!(&client.backend, Backend::Remote(c) if c.wants_sse_fallback());
            return Err((
                err.context(format!("MCP server '{name}' failed to initialize")),
                wants_sse,
            ));
        }
        client
            .handle
            .refresh_tools()
            .await
            .with_context(|| format!("MCP server '{name}' failed to list tools"))
            .map_err(|err| (err, false))?;

        crate::logging::info(&format!(
            "MCP: Connected to '{}' with {} tools",
            name,
            client.handle.tools().len()
        ));
        Ok(client)
    }

    /// Get a shareable handle to this client
    pub fn handle(&self) -> McpHandle {
        self.handle.clone()
    }

    /// Initialize the MCP connection
    async fn initialize(&mut self) -> Result<()> {
        // Remote servers get the newest revision we speak; older servers
        // answer with the version they support, which is fine because jcode
        // only uses methods common to every revision.
        let protocol_version = match &self.backend {
            Backend::Stdio(_) => "2024-11-05",
            Backend::Remote(connection) if connection.is_legacy() => "2024-11-05",
            Backend::Remote(_) => "2025-06-18",
        };
        let params = InitializeParams {
            protocol_version: protocol_version.to_string(),
            capabilities: ClientCapabilities::default(),
            client_info: ClientInfo {
                name: "jcode".to_string(),
                version: jcode_build_meta::pkg_version().to_string(),
            },
        };

        let response = self
            .handle
            .request("initialize", Some(serde_json::to_value(params)?))
            .await?;

        {
            let result = response
                .result
                .context("MCP initialize response has no result")?;
            let init_result: InitializeResult = serde_json::from_value(result)?;
            if let Backend::Remote(connection) = &self.backend {
                if !matches!(
                    init_result.protocol_version.as_str(),
                    "2024-11-05" | "2025-03-26" | "2025-06-18"
                ) {
                    anyhow::bail!(
                        "MCP server negotiated unsupported protocol version: {}",
                        init_result.protocol_version
                    );
                }
                connection.set_protocol_version(&init_result.protocol_version);
            }
            *self
                .handle
                .server_info
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = init_result.server_info;
            *self
                .handle
                .instructions
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = init_result
                .instructions
                .filter(|text| !text.trim().is_empty());
            *self
                .handle
                .capabilities
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = init_result.capabilities;
        }

        // Send initialized notification
        let notif = JsonRpcNotification::new("notifications/initialized", None);
        let msg = serde_json::to_string(&notif)? + "\n";
        self.handle.writer_tx.send(msg).await?;

        Ok(())
    }

    /// Check if server is still running
    pub fn is_running(&mut self) -> bool {
        match &mut self.backend {
            Backend::Stdio(child) => matches!(child.try_wait(), Ok(None)),
            Backend::Remote(connection) => connection.is_running(),
        }
    }

    /// Whether this client talks to a remote server.
    pub fn is_remote(&self) -> bool {
        matches!(self.backend, Backend::Remote(_))
    }

    /// Shutdown the server
    pub async fn shutdown(&mut self) {
        match &mut self.backend {
            Backend::Stdio(child) => {
                let _ = self
                    .handle
                    .writer_tx
                    .send("{\"jsonrpc\":\"2.0\",\"method\":\"shutdown\"}\n".to_string())
                    .await;

                tokio::time::sleep(std::time::Duration::from_millis(100)).await;

                kill_process_group(child);
                let _ = child.kill().await;
            }
            Backend::Remote(connection) => connection.shutdown().await,
        }
    }

    // === Legacy compatibility methods that delegate to handle ===

    pub fn name(&self) -> &str {
        &self.handle.name
    }

    pub fn server_info(&self) -> Option<ServerInfo> {
        self.handle.server_info()
    }

    pub fn tools(&self) -> Vec<McpToolDef> {
        self.handle.tools()
    }

    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<ToolCallResult> {
        self.handle.call_tool(name, arguments).await
    }

    pub async fn refresh_tools(&self) -> Result<()> {
        self.handle.refresh_tools().await
    }
}

tokio::task_local! {
    /// Set while a user explicitly asked to connect a server. Background
    /// auto-connects (daemon startup, session start) leave it unset.
    static INTERACTIVE_CONNECT: bool;
}

/// Run `fut` as a user-initiated connect, allowing MCP children (for example
/// `mcp-remote`) to open an OAuth browser window.
pub async fn interactive_connect<F: std::future::Future>(fut: F) -> F::Output {
    INTERACTIVE_CONNECT.scope(true, fut).await
}

/// Background auto-connects must never pop browser windows. `mcp-remote` and
/// similar wrappers open an OAuth page whenever tokens are missing, which made
/// every reboot spawn a pile of sign-in tabs. Hide the graphical session and
/// point `BROWSER` at a no-op so openers fail and the server reports an auth
/// error instead. Explicitly configured env values are respected.
fn suppress_browser_launch(env: &mut HashMap<String, String>, explicit: &HashMap<String, String>) {
    for key in ["DISPLAY", "WAYLAND_DISPLAY"] {
        if !explicit.contains_key(key) {
            env.remove(key);
        }
    }
    if !explicit.contains_key("BROWSER") {
        env.insert("BROWSER".to_string(), "true".to_string());
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        if let Backend::Stdio(child) = &mut self.backend {
            kill_process_group(child);
            if let Err(error) = child.start_kill() {
                crate::logging::info(&format!("MCP child cleanup failed: {error}"));
            }
        }
    }
}

fn kill_process_group(child: &Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SAFETY: the child leads its own process group (process_group(0)).
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = child;
}

#[cfg(all(test, unix))]
#[path = "process_isolation_tests.rs"]
mod process_isolation_tests;

#[cfg(all(test, unix))]
mod tests {
    use super::{McpClient, is_sensitive_inherited_env_key, mcp_child_env};
    use crate::mcp::protocol::McpServerConfig;
    use std::collections::HashMap;

    #[test]
    fn background_connect_env_cannot_open_browser() {
        let mut env: HashMap<String, String> = [
            ("DISPLAY", ":0"),
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("PATH", "/usr/bin"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        super::suppress_browser_launch(&mut env, &HashMap::new());
        assert!(!env.contains_key("DISPLAY"));
        assert!(!env.contains_key("WAYLAND_DISPLAY"));
        assert_eq!(env.get("BROWSER").map(String::as_str), Some("true"));
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin"));

        let explicit: HashMap<String, String> = [("DISPLAY".to_string(), ":1".to_string())]
            .into_iter()
            .collect();
        let mut env = explicit.clone();
        super::suppress_browser_launch(&mut env, &explicit);
        assert_eq!(env.get("DISPLAY").map(String::as_str), Some(":1"));
    }

    #[test]
    fn inherited_mcp_env_scrubs_provider_credentials() {
        for key in [
            "ANTHROPIC_API_KEY",
            "openai_api_key",
            "CURSOR_ACCESS_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "GOOGLE_APPLICATION_CREDENTIALS",
        ] {
            assert!(is_sensitive_inherited_env_key(key), "must scrub {key}");
        }
        for key in ["PATH", "HOME", "RUST_LOG", "JCODE_OPENROUTER_API_KEY_NAME"] {
            assert!(!is_sensitive_inherited_env_key(key), "must preserve {key}");
        }
    }

    #[test]
    fn explicit_mcp_env_can_opt_a_credential_back_in() {
        let inherited = HashMap::from([
            ("PATH".to_string(), "/bin".to_string()),
            ("ANTHROPIC_API_KEY".to_string(), "daemon-secret".to_string()),
        ]);
        let explicit = HashMap::from([(
            "ANTHROPIC_API_KEY".to_string(),
            "server-specific-secret".to_string(),
        )]);

        let env = mcp_child_env(inherited, &explicit);
        assert_eq!(env.get("PATH").map(String::as_str), Some("/bin"));
        assert_eq!(
            env.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("server-specific-secret")
        );
    }

    /// A minimal fake stdio MCP server (shell script) that reports its own
    /// process cwd as the serverInfo name.
    pub(super) fn fake_server_config() -> McpServerConfig {
        let script = r#"
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"%s","version":"0"}}}\n' "$PWD"
      ;;
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}\n'
      ;;
  esac
done
"#;
        McpServerConfig {
            command: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            env: Default::default(),
            shared: false,
            transport: None,
            url: None,
            headers: std::collections::HashMap::new(),
            enabled: None,
            disabled: None,
            timeout_secs: None,
            oauth: None,
        }
    }

    #[tokio::test]
    async fn tools_list_paging_stops_on_a_repeated_cursor_and_keeps_instructions() {
        // Every tools/list page says there is a next page with cursor "a".
        let script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{},"instructions":"Use me well","serverInfo":{"name":"pager","version":"0"}}}\n' "$id"
      ;;
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"t","inputSchema":{"type":"object"}}],"nextCursor":"a"}}\n' "$id"
      ;;
  esac
done
"#;
        let config = McpServerConfig {
            args: vec!["-c".to_string(), script.to_string()],
            ..fake_server_config()
        };
        let client = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            McpClient::connect("pager".to_string(), &config),
        )
        .await
        .expect("a cycling cursor must not hang connect")
        .expect("connect");
        // First page, then the page for cursor "a"; the repeat ends paging.
        assert_eq!(client.tools().len(), 2);
        assert_eq!(
            client.handle().instructions().as_deref(),
            Some("Use me well")
        );
    }

    #[tokio::test]
    async fn connect_fails_fast_when_server_exits_before_initialize() {
        // A server that prints to stderr and exits before answering
        // `initialize` must fail connect promptly, even with a huge
        // `timeout_secs` (previously the pending request waited it out).
        let config = McpServerConfig {
            command: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "echo boom >&2; exit 1".to_string()],
            timeout_secs: Some(86_400),
            ..fake_server_config()
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            McpClient::connect("dead".to_string(), &config),
        )
        .await
        .expect("connect must not hang on a server that exited");
        let err = format!("{:#}", result.err().expect("connect must fail"));
        assert!(err.contains("exited"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn connect_in_dir_sets_subprocess_cwd() {
        // Issue #557: owned MCP servers must run in the session project dir.
        let dir = tempfile::tempdir().expect("tempdir");
        let expected = dir.path().canonicalize().expect("canonicalize");

        let client = McpClient::connect_in_dir(
            "cwd-test".to_string(),
            &fake_server_config(),
            Some(dir.path()),
        )
        .await
        .expect("connect");

        let reported = client.server_info().expect("server info").name;
        assert_eq!(
            std::path::Path::new(&reported)
                .canonicalize()
                .expect("canonicalize reported"),
            expected
        );
    }

    #[tokio::test]
    async fn connect_in_dir_missing_dir_falls_back_to_inherited_cwd() {
        let client = McpClient::connect_in_dir(
            "cwd-fallback-test".to_string(),
            &fake_server_config(),
            Some(std::path::Path::new("/nonexistent/jcode-557")),
        )
        .await
        .expect("connect should fall back to inherited cwd");

        let reported = client.server_info().expect("server info").name;
        assert!(!reported.is_empty());
    }
}
