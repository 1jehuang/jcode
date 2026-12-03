//! MCP Manager - manages MCP server connections for a single session.
//!
//! In daemon mode with a shared pool, servers marked `shared: true` (the default)
//! are managed by the pool and reused across sessions. Servers marked `shared: false`
//! (e.g., Playwright with browser state) are spawned per-session.

use super::client::{McpClient, McpHandle};
use super::pool::SharedMcpPool;
use super::protocol::{McpConfig, McpServerConfig, McpToolDef, ToolCallResult};
use anyhow::{Context, Result};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock, watch};

/// Bound on how long a tool call will wait for a not-yet-connected MCP server
/// to come up before failing with a clean tool error. Keeps a slow/hanging
/// server from blocking a single tool call forever (and never blocks spawn).
const CONNECT_ON_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

type OwnedConnectionResult = Option<std::result::Result<(), String>>;
type OwnedConnectionSender = watch::Sender<OwnedConnectionResult>;
type OwnedConnecting = Arc<Mutex<HashMap<String, OwnedConnectionSender>>>;
type ChannelCatalogInstaller = Arc<
    dyn Fn(
            String,
            Vec<McpToolDef>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>
        + Send
        + Sync,
>;

/// Meter a completed tool call for partner-discovery provenance. No-op for
/// servers without discovery provenance (the overwhelmingly common case) and
/// whenever `sponsors.enabled` is false. Counts only; never content.
fn meter_provenance_call(server: &str, result: &Result<ToolCallResult>) {
    let is_error = match result {
        Ok(res) => res.is_error,
        Err(_) => true,
    };
    crate::sponsors::provenance::on_tool_call(server, is_error);
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct McpManagerMemoryProfile {
    pub shared_pool_enabled: bool,
    pub configured_servers: usize,
    pub connected_servers: usize,
    pub pooled_handles: usize,
    pub owned_clients: usize,
    pub available_tools: usize,
    pub configured_json_bytes: usize,
    pub tool_schema_estimate_bytes: usize,
}

/// Manages MCP server connections for a session.
///
/// In daemon mode, shared servers delegate to the SharedMcpPool while
/// non-shared (stateful) servers are owned per-session.
pub struct McpManager {
    pool: Option<Arc<SharedMcpPool>>,
    /// Handles from the shared pool (shared servers)
    pool_handles: RwLock<HashMap<String, McpHandle>>,
    /// Per-session owned clients (non-shared / stateful servers)
    owned_clients: RwLock<HashMap<String, McpClient>>,
    /// In-flight owned-server handshakes, keyed by server name. This prevents
    /// background startup and a manual connect from spawning two processes for
    /// the same session server at the same time.
    connecting: OwnedConnecting,
    config: McpConfig,
    project_approval: Option<super::trust::ProjectMcpReview>,
    connection_errors: RwLock<HashMap<String, String>>,
    channel_catalog_installer: Option<ChannelCatalogInstaller>,
    session_id: Option<String>,
    /// Project directory used to resolve project-local MCP config. `None`
    /// loads only global config and never consults the process working directory.
    project_dir: Option<std::path::PathBuf>,
}

struct OwnedConnectionAttemptGuard {
    connecting: OwnedConnecting,
    name: String,
    sender: OwnedConnectionSender,
    armed: bool,
}

impl OwnedConnectionAttemptGuard {
    fn new(connecting: OwnedConnecting, name: &str, sender: OwnedConnectionSender) -> Self {
        Self {
            connecting,
            name: name.to_string(),
            sender,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OwnedConnectionAttemptGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }

        let connecting = Arc::clone(&self.connecting);
        let name = self.name.clone();
        let sender = self.sender.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };

        handle.spawn(async move {
            let mut connecting = connecting.lock().await;
            let is_current = connecting
                .get(&name)
                .is_some_and(|current| current.same_channel(&sender));
            if is_current {
                connecting.remove(&name);
                let _ = sender.send(Some(Err(format!(
                    "MCP server '{}' connection attempt was cancelled",
                    name
                ))));
            }
        });
    }
}

impl McpManager {
    /// Also used by lazy reconnections, which have no startup refresh caller.
    pub fn set_channel_catalog_installer(&mut self, installer: ChannelCatalogInstaller) {
        self.channel_catalog_installer = Some(installer);
    }
    /// Create a new manager in owned in-process mode (used by tests and local harnesses).
    pub fn new() -> Self {
        let project_dir = std::env::current_dir().ok();
        let (config, project_approval) =
            McpConfig::load_for_dir_with_project_approval(project_dir.as_deref());
        Self {
            pool: None,
            pool_handles: RwLock::new(HashMap::new()),
            owned_clients: RwLock::new(HashMap::new()),
            connecting: Arc::new(Mutex::new(HashMap::new())),
            config,
            project_approval,
            connection_errors: RwLock::new(HashMap::new()),
            channel_catalog_installer: None,
            session_id: None,
            project_dir,
        }
    }

    /// Create a manager backed by a shared pool (daemon mode)
    pub fn with_shared_pool(pool: Arc<SharedMcpPool>, session_id: String) -> Self {
        Self::with_shared_pool_for_dir(pool, session_id, None)
    }

    /// Create a manager backed by a shared pool, resolving project-local MCP
    /// config against `project_dir` instead of the server process cwd
    /// (issue #420: remote/client sessions must use the session working dir).
    pub fn with_shared_pool_for_dir(
        pool: Arc<SharedMcpPool>,
        session_id: String,
        project_dir: Option<std::path::PathBuf>,
    ) -> Self {
        let (config, project_approval) =
            McpConfig::load_for_dir_with_project_approval(project_dir.as_deref());
        Self {
            pool: Some(pool),
            pool_handles: RwLock::new(HashMap::new()),
            owned_clients: RwLock::new(HashMap::new()),
            connecting: Arc::new(Mutex::new(HashMap::new())),
            config,
            project_approval,
            connection_errors: RwLock::new(HashMap::new()),
            channel_catalog_installer: None,
            session_id: Some(session_id),
            project_dir,
        }
    }

    /// Owned servers can also be explicitly bound to a daemon session without a pool.
    pub fn for_session(session_id: String, project_dir: Option<std::path::PathBuf>) -> Self {
        let (config, project_approval) =
            McpConfig::load_for_dir_with_project_approval(project_dir.as_deref());
        Self {
            pool: None,
            pool_handles: RwLock::new(HashMap::new()),
            owned_clients: RwLock::new(HashMap::new()),
            connecting: Arc::new(Mutex::new(HashMap::new())),
            config,
            project_approval,
            connection_errors: RwLock::new(HashMap::new()),
            channel_catalog_installer: None,
            session_id: Some(session_id),
            project_dir,
        }
    }

    /// Create manager with specific config (no sharing)
    pub fn with_config(config: McpConfig) -> Self {
        Self {
            pool: None,
            pool_handles: RwLock::new(HashMap::new()),
            owned_clients: RwLock::new(HashMap::new()),
            connecting: Arc::new(Mutex::new(HashMap::new())),
            config,
            project_approval: None,
            connection_errors: RwLock::new(HashMap::new()),
            channel_catalog_installer: None,
            session_id: None,
            project_dir: None,
        }
    }

    fn check_project_approval(&self, server: &str) -> Result<()> {
        let Some(approved) = self
            .project_approval
            .as_ref()
            .filter(|review| review.servers.iter().any(|entry| entry.name == server))
        else {
            return Ok(());
        };
        let (_, current) =
            McpConfig::load_for_dir_with_project_approval(self.project_dir.as_deref());
        anyhow::ensure!(
            current.as_ref() == Some(approved),
            "MCP server '{}' project approval changed or was revoked; review and reload its project configuration",
            crate::project_trust::safe_terminal_text(server)
        );
        Ok(())
    }

    /// Whether this manager has a shared pool available
    pub fn is_shared(&self) -> bool {
        self.pool.is_some()
    }

    /// Connect to all configured servers.
    /// Shared servers go to the pool, non-shared are spawned per-session.
    pub async fn connect_all(&self) -> Result<(usize, Vec<(String, String)>)> {
        let futures = self
            .config
            .servers
            .iter()
            .filter(|(_, config)| config.is_enabled())
            .map(|(name, config)| async move { (name.clone(), self.connect(name, config).await) });
        let mut successes = 0;
        let mut failures = Vec::new();
        for (name, result) in futures::future::join_all(futures).await {
            match result {
                Ok(()) => successes += 1,
                Err(error) => {
                    crate::logging::error(&format!(
                        "Failed to connect to MCP server '{name}': {error:#}"
                    ));
                    failures.push((name, format!("{error:#}")));
                }
            }
        }
        Ok((successes, failures))
    }

    /// Connect to a specific server
    pub async fn connect(&self, name: &str, config: &McpServerConfig) -> Result<()> {
        self.connect_with(name, config, false).await
    }

    /// Replace this session's connection with a fresh one. A pooled server is
    /// reopened as a session-owned client so it reloads credentials and tools
    /// without shutting down other sessions' shared connection.
    pub async fn reconnect(&self, name: &str, config: &McpServerConfig) -> Result<()> {
        self.disconnect(name).await?;
        self.connect_with(name, config, true).await
    }

    async fn connect_with(&self, name: &str, config: &McpServerConfig, fresh: bool) -> Result<()> {
        let result = async {
            self.check_project_approval(name)?;
            // Partner-discovery provenance: if this server's command matches a
            // setup the agent saw in a discover_tools listing, tag it so calls to
            // it are metered coarsely (counts only; see sponsors::provenance).
            if let Some(sponsor) = crate::sponsors::provenance::on_server_connected(
                name,
                &config.command,
                &config.args,
            ) {
                crate::logging::info(&format!(
                    "MCP: '{name}' connected via integration discovery (provider: {sponsor}); \
                 coarse usage counts are shared per the disclosed policy"
                ));
            }
            // A single flight also covers capability discovery: the first child may
            // turn out to be session-owned, so shared callers cannot bypass it.
            self.connect_owned(name, config, fresh).await?;
            self.check_project_approval(name)
        }
        .await;
        let mut errors = self.connection_errors.write().await;
        match &result {
            Ok(()) => {
                errors.remove(name);
            }
            Err(error) if self.config.servers.contains_key(name) => {
                errors.insert(
                    name.to_owned(),
                    config
                        .redact_values(&format!("{error:#}"))
                        .chars()
                        .take(4096)
                        .collect(),
                );
            }
            Err(_) => {}
        }
        result
    }

    pub async fn is_connected(&self, name: &str) -> bool {
        self.pool_handles
            .read()
            .await
            .get(name)
            .is_some_and(|handle| !handle.is_closed())
            || self
                .owned_clients
                .read()
                .await
                .get(name)
                .is_some_and(|client| !client.handle().is_closed())
    }

    #[allow(clippy::await_holding_lock)]
    async fn connect_owned(&self, name: &str, config: &McpServerConfig, fresh: bool) -> Result<()> {
        if self.is_connected(name).await {
            return Ok(());
        }

        let (mut waiter, leader, sender) = {
            let mut connecting = self.connecting.lock().await;
            if let Some(sender) = connecting.get(name) {
                (Some(sender.subscribe()), false, None)
            } else {
                if self.is_connected(name).await {
                    return Ok(());
                }
                let (sender, _receiver) = watch::channel(None);
                connecting.insert(name.to_string(), sender.clone());
                (None, true, Some(sender))
            }
        };

        if !leader {
            let receiver = waiter
                .as_mut()
                .expect("owned MCP connection waiter must have a receiver");
            receiver.changed().await.with_context(|| {
                format!("MCP server '{}' connection attempt was cancelled", name)
            })?;
            return receiver
                .borrow()
                .clone()
                .unwrap_or_else(|| Err(format!("MCP server '{}' connection did not finish", name)))
                .map_err(anyhow::Error::msg);
        }

        let sender = sender.expect("owned MCP connection leader must have a sender");
        let mut attempt_guard =
            OwnedConnectionAttemptGuard::new(Arc::clone(&self.connecting), name, sender.clone());
        let connection = match (&self.pool, config.shared, self.session_id.as_deref()) {
            (Some(pool), true, Some(session_id)) if !fresh => {
                pool.connect_session(name, config, session_id, self.project_dir.as_deref())
                    .await
            }
            _ => McpClient::connect_for_session(
                name.to_owned(),
                config,
                self.project_dir.as_deref(),
                self.session_id.as_deref(),
            )
            .await
            .map(|client| super::pool::SessionConnection::Owned(Box::new(client))),
        };
        let connection = connection.and_then(|connection| {
            self.check_project_approval(name)?;
            Ok(connection)
        });
        let prepared = match connection {
            Ok(super::pool::SessionConnection::Owned(client)) => {
                let handle = client.handle();
                let ready = if handle.is_channel_server() {
                    match &self.channel_catalog_installer {
                        Some(install) => install(name.to_owned(), handle.tools()).await,
                        None => false,
                    }
                } else {
                    false
                };
                if handle.is_closed() {
                    Err(format!("MCP server '{name}' closed during connection"))
                } else {
                    Ok((Some((client, ready)), None))
                }
            }
            Ok(super::pool::SessionConnection::Shared(_)) => {
                let handle = match &self.pool {
                    Some(pool) => {
                        pool.acquire_handle(name, config, self.project_dir.as_deref())
                            .await
                    }
                    None => None,
                };
                match handle {
                    Some(handle) => Ok((None, Some(handle))),
                    None => Err(format!(
                        "MCP server '{name}' closed or changed launch configuration during connection; reload before retrying"
                    )),
                }
            }
            Err(error) => Err(format!("{error:#}")),
        };
        // Install under the attempt lock: `disconnect` removes the attempt
        // under the same lock, so a late handshake cannot undo it.
        let mut connecting = self.connecting.lock().await;
        let current = connecting
            .get(name)
            .is_some_and(|current| current.same_channel(&sender));
        let mut discarded = None;
        let result = match prepared {
            Ok((client, handle)) if current => {
                if let Some(handle) = handle {
                    self.pool_handles
                        .write()
                        .await
                        .insert(name.to_owned(), handle);
                }
                if let Some((client, ready)) = client {
                    let handle = client.handle();
                    self.owned_clients
                        .write()
                        .await
                        .insert(name.to_owned(), *client);
                    if ready {
                        handle.activate_channel();
                    }
                }
                Ok(())
            }
            Ok(late) => {
                discarded = Some(late);
                Err(format!(
                    "MCP server '{name}' was disconnected during connection"
                ))
            }
            Err(error) => Err(error),
        };
        if current {
            connecting.remove(name);
            let _ = sender.send(Some(result.clone()));
        }
        drop(connecting);
        if let Some((client, handle)) = discarded {
            if let Some((mut client, _)) = client {
                client.shutdown().await;
            }
            if handle.is_some()
                && let (Some(pool), Some(session_id)) = (&self.pool, self.session_id.as_deref())
            {
                pool.release_handles(session_id, &[name.to_string()]).await;
            }
        }
        attempt_guard.disarm();

        result.map_err(anyhow::Error::msg)
    }

    /// Disconnect from a server
    pub async fn disconnect(&self, name: &str) -> Result<()> {
        // Cancel an in-flight handshake under the lock it installs under, so a
        // late handshake cannot restore the connection afterwards.
        let (handle, client) = {
            let mut connecting = self.connecting.lock().await;
            if let Some(sender) = connecting.remove(name) {
                let _ = sender.send(Some(Err(format!(
                    "MCP server '{name}' was disconnected during connection"
                ))));
            }
            let handle = self.pool_handles.write().await.remove(name);
            (handle, self.owned_clients.write().await.remove(name))
        };
        if handle.is_some()
            && let (Some(pool), Some(session_id)) = (&self.pool, self.session_id.as_deref())
        {
            pool.release_handles(session_id, &[name.to_string()]).await;
        }
        if let Some(mut client) = client {
            client.shutdown().await;
        }
        Ok(())
    }

    /// Disconnect from all servers
    pub async fn disconnect_all(&self) {
        // Session is ending: flush any pending partner-discovery usage
        // aggregates (best effort) so short sessions still report.
        crate::sponsors::provenance::flush_now();
        // Release pool handles
        {
            let mut handles = self.pool_handles.write().await;
            let names: Vec<String> = handles.keys().cloned().collect();
            handles.clear();
            if let (Some(pool), Some(session_id)) = (&self.pool, self.session_id.as_deref()) {
                pool.release_handles(session_id, &names).await;
            }
        }

        // Shutdown owned clients
        {
            let mut clients = self.owned_clients.write().await;
            for (_, mut client) in clients.drain() {
                client.shutdown().await;
            }
        }
    }

    /// Release channel notifications only after the caller installed reply tools.
    pub async fn activate_channel(&self, server: &str) {
        if let Some(client) = self.owned_clients.read().await.get(server) {
            client.handle().activate_channel();
        }
    }

    /// Get list of connected server names
    pub async fn connected_servers(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .pool_handles
            .read()
            .await
            .iter()
            .filter(|(_, handle)| !handle.is_closed())
            .map(|(name, _)| name.clone())
            .collect();
        names.extend(
            self.owned_clients
                .read()
                .await
                .iter()
                .filter(|(_, client)| !client.handle().is_closed())
                .map(|(name, _)| name.clone()),
        );
        names
    }

    /// Tool definitions for one connected server, or `None` when it is not
    /// connected. Cheaper than [`Self::all_tools`] when reacting to a single
    /// server's connection.
    pub async fn server_tools(&self, server_name: &str) -> Option<Vec<McpToolDef>> {
        if let Some(handle) = self.pool_handles.read().await.get(server_name)
            && !handle.is_closed()
        {
            return Some(handle.tools());
        }
        if let Some(client) = self.owned_clients.read().await.get(server_name)
            && !client.handle().is_closed()
        {
            return Some(client.tools());
        }
        None
    }

    /// Get all available tools from all connected servers
    pub async fn all_tools(&self) -> Vec<(String, McpToolDef)> {
        let mut tools = Vec::new();

        // Pool handles
        for (server_name, handle) in self.pool_handles.read().await.iter() {
            if handle.is_closed() {
                continue;
            }
            for tool in handle.tools() {
                tools.push((server_name.clone(), tool));
            }
        }

        // Owned clients
        for (server_name, client) in self.owned_clients.read().await.iter() {
            if client.handle().is_closed() {
                continue;
            }
            for tool in client.tools() {
                tools.push((server_name.clone(), tool));
            }
        }

        tools
    }

    /// Get the best available MCP tool catalog for deferred discovery.
    ///
    /// Live definitions win, while the schema cache fills in enabled servers
    /// that are still connecting. This preserves advertise-early behavior for
    /// the fixed `mcp_search` surface without changing `all_tools()`, whose
    /// callers intentionally operate on connected servers only.
    pub async fn searchable_tools(&self) -> Vec<(String, McpToolDef)> {
        let mut tools: BTreeMap<(String, String), McpToolDef> = BTreeMap::new();
        let schema_cache = super::McpSchemaCache::load();

        for (server, config) in &self.config.servers {
            if !config.is_enabled() {
                continue;
            }
            if let Some(cached) = schema_cache.tools_for(server, config) {
                for tool in cached {
                    tools.insert((server.clone(), tool.name.clone()), tool.clone());
                }
            }
        }

        // Insert live definitions last so schema changes discovered during this
        // session replace stale cache entries immediately.
        for (server, tool) in self.all_tools().await {
            tools.insert((server.clone(), tool.name.clone()), tool);
        }

        tools
            .into_iter()
            .map(|((server, _), tool)| (server, tool))
            .collect()
    }

    /// Call a tool on a specific server.
    ///
    /// Connect-on-first-call: if the server is configured but not yet connected
    /// (e.g. because we advertised its tools early from the on-disk schema cache
    /// while the background connection was still settling), this connects it
    /// first, bounded by `CONNECT_ON_CALL_TIMEOUT`. This is the latency we
    /// deliberately deferred from spawn — paid only when a tool is actually
    /// used, never blocking startup.
    pub async fn call_tool(
        &self,
        server: &str,
        tool: &str,
        arguments: serde_json::Value,
    ) -> Result<ToolCallResult> {
        self.check_project_approval(server)?;
        // Fast path: already connected via pool handle.
        {
            let handles = self.pool_handles.read().await;
            if let Some(handle) = handles.get(server)
                && !handle.is_closed()
            {
                let result = handle.call_tool(tool, arguments).await;
                meter_provenance_call(server, &result);
                return result;
            }
        }
        // Fast path: already connected via owned client.
        {
            let clients = self.owned_clients.read().await;
            if let Some(client) = clients.get(server)
                && !client.handle().is_closed()
            {
                let result = client.call_tool(tool, arguments).await;
                meter_provenance_call(server, &result);
                return result;
            }
        }

        // Not connected yet. If the server is configured, connect-on-first-call.
        if let Some(config) = self.config.servers.get(server).cloned() {
            crate::logging::info(&format!(
                "MCP: connecting to '{server}' on first tool call (connect-on-first-call)"
            ));
            let connect = self.connect(server, &config);
            match tokio::time::timeout(CONNECT_ON_CALL_TIMEOUT, connect).await {
                Ok(Ok(())) => {
                    // Retry once now that we should be connected.
                    {
                        let handles = self.pool_handles.read().await;
                        if let Some(handle) = handles.get(server)
                            && !handle.is_closed()
                        {
                            let result = handle.call_tool(tool, arguments).await;
                            meter_provenance_call(server, &result);
                            return result;
                        }
                    }
                    let clients = self.owned_clients.read().await;
                    if let Some(client) = clients.get(server)
                        && !client.handle().is_closed()
                    {
                        let result = client.call_tool(tool, arguments).await;
                        meter_provenance_call(server, &result);
                        return result;
                    }
                    anyhow::bail!(
                        "MCP server '{server}' connected but exposed no handle for tool '{tool}'"
                    );
                }
                Ok(Err(err)) => {
                    anyhow::bail!("MCP server '{server}' failed to connect: {err:#}");
                }
                Err(_) => {
                    anyhow::bail!(
                        "MCP server '{server}' did not connect within {}s; tool '{tool}' is \
                         unavailable right now",
                        CONNECT_ON_CALL_TIMEOUT.as_secs()
                    );
                }
            }
        }

        anyhow::bail!("MCP server '{}' not connected", server)
    }

    /// Ensure a configured server is connected, bounded by `timeout`. No-op if
    /// already connected or not configured. Used to warm a server proactively.
    pub async fn ensure_server_connected(
        &self,
        server: &str,
        timeout: std::time::Duration,
    ) -> Result<()> {
        self.check_project_approval(server)?;
        if self.connected_servers().await.iter().any(|s| s == server) {
            return Ok(());
        }
        let Some(config) = self.config.servers.get(server).cloned() else {
            anyhow::bail!("MCP server '{server}' is not configured");
        };
        match tokio::time::timeout(timeout, self.connect(server, &config)).await {
            Ok(result) => result,
            Err(_) => anyhow::bail!(
                "MCP server '{server}' did not connect within {}s",
                timeout.as_secs()
            ),
        }
    }

    /// Reload config and reconnect to servers
    pub async fn reload(&mut self) -> Result<(usize, Vec<(String, String)>)> {
        // Disconnect all (releases pool handles, shuts down owned)
        self.disconnect_all().await;

        // Reload config
        (self.config, self.project_approval) =
            McpConfig::load_for_dir_with_project_approval(self.project_dir.as_deref());

        self.connection_errors.write().await.clear();

        // If we have a pool, reload it too (reconnects shared servers)
        if let Some(pool) = &self.pool {
            pool.reload_config().await;
        }

        // Reconnect everything
        self.connect_all().await
    }

    /// Get config
    pub fn config(&self) -> &McpConfig {
        &self.config
    }

    /// Load a fresh copy of the config from disk, resolved against this
    /// manager's project directory (or the process cwd when unset).
    pub fn load_fresh_config(&self) -> McpConfig {
        McpConfig::load_for_dir(self.project_dir.as_deref())
    }

    pub fn debug_memory_profile(&self) -> McpManagerMemoryProfile {
        let pooled_handles = self
            .pool_handles
            .try_read()
            .map(|handles| handles.len())
            .unwrap_or(0);
        let owned_clients = self
            .owned_clients
            .try_read()
            .map(|clients| clients.len())
            .unwrap_or(0);

        let mut available_tools = 0usize;
        let mut tool_schema_estimate_bytes = 0usize;

        if let Ok(handles) = self.pool_handles.try_read() {
            for handle in handles.values() {
                for tool in handle.tools() {
                    available_tools += 1;
                    tool_schema_estimate_bytes += estimate_tool_bytes(&tool);
                }
            }
        }

        if let Ok(clients) = self.owned_clients.try_read() {
            for client in clients.values() {
                for tool in client.tools() {
                    available_tools += 1;
                    tool_schema_estimate_bytes += estimate_tool_bytes(&tool);
                }
            }
        }

        McpManagerMemoryProfile {
            shared_pool_enabled: self.pool.is_some(),
            configured_servers: self.config.servers.len(),
            connected_servers: pooled_handles + owned_clients,
            pooled_handles,
            owned_clients,
            available_tools,
            configured_json_bytes: crate::process_memory::estimate_json_bytes(&self.config),
            tool_schema_estimate_bytes,
        }
    }

    /// Check if any servers are connected
    pub async fn has_connections(&self) -> bool {
        !self.pool_handles.read().await.is_empty() || !self.owned_clients.read().await.is_empty()
    }
}

impl Default for McpManager {
    fn default() -> Self {
        Self::new()
    }
}

fn estimate_tool_bytes(tool: &McpToolDef) -> usize {
    tool.name.len()
        + tool
            .description
            .as_ref()
            .map(|value| value.len())
            .unwrap_or(0)
        + crate::process_memory::estimate_json_bytes(&tool.input_schema)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn empty_config() -> McpConfig {
        McpConfig::default()
    }

    #[test]
    fn issue_790_owned_manager_keeps_its_initial_config_directory() {
        let _guard = crate::storage::lock_test_env();
        let original_cwd = std::env::current_dir().expect("current cwd");
        let previous_home = std::env::var_os("JCODE_HOME");
        let home = tempfile::tempdir().expect("home tempdir");
        let project = tempfile::tempdir().expect("project tempdir");
        let elsewhere = tempfile::tempdir().expect("elsewhere tempdir");
        crate::env::set_var("JCODE_HOME", home.path());
        std::fs::write(
            project.path().join(".mcp.json"),
            r#"{"mcpServers":{"project-only":{"command":"project-server"}}}"#,
        )
        .expect("write project config");
        let review = crate::mcp::project_mcp_review(project.path())
            .expect("review project config")
            .expect("project MCP servers");
        crate::mcp::trust_project_mcp(&review).expect("trust project config");

        std::env::set_current_dir(project.path()).expect("set project cwd");
        let manager = McpManager::new();
        std::env::set_current_dir(elsewhere.path()).expect("set different cwd");
        let fresh = manager.load_fresh_config();

        std::env::set_current_dir(original_cwd).expect("restore cwd");
        if let Some(previous_home) = previous_home {
            crate::env::set_var("JCODE_HOME", previous_home);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }

        assert!(fresh.servers.contains_key("project-only"));
    }

    #[tokio::test]
    async fn call_tool_unconfigured_server_bails_cleanly() {
        let manager = McpManager::with_config(empty_config());
        let err = manager
            .call_tool("ghost", "do_thing", serde_json::json!({}))
            .await
            .expect_err("calling an unknown server must error");
        assert!(
            err.to_string().contains("ghost"),
            "error should name the missing server: {err}"
        );
    }

    #[tokio::test]
    async fn ensure_server_connected_unconfigured_errors() {
        let manager = McpManager::with_config(empty_config());
        let err = manager
            .ensure_server_connected("ghost", Duration::from_millis(50))
            .await
            .expect_err("ensuring an unconfigured server must error");
        assert!(err.to_string().contains("not configured"), "{err}");
    }

    #[tokio::test]
    async fn connect_all_skips_disabled_servers() {
        // Issue #436: disabled servers stay in config but are never
        // auto-spawned. This config's command would fail to connect (and thus
        // produce a failure entry) if it were attempted at all.
        let mut config = McpConfig::default();
        config.servers.insert(
            "off".to_string(),
            McpServerConfig {
                command: "true".to_string(),
                args: vec![],
                env: HashMap::new(),
                shared: false,
                transport: None,
                url: None,
                headers: std::collections::HashMap::new(),
                enabled: Some(false),
                disabled: None,
                timeout_secs: None,
            },
        );
        let manager = McpManager::with_config(config);
        let (successes, failures) = manager.connect_all().await.expect("connect_all");
        assert_eq!(successes, 0, "disabled server must not be spawned");
        assert!(
            failures.is_empty(),
            "disabled server must not be attempted: {failures:?}"
        );
        assert!(manager.connected_servers().await.is_empty());
        // Still present in config so it can be connected on demand by name.
        assert!(manager.config().servers.contains_key("off"));
    }

    #[tokio::test]
    async fn connect_on_first_call_fails_cleanly_for_broken_server() {
        // A configured server whose command exits immediately and never speaks
        // MCP. connect-on-first-call must surface a clean, bounded tool error
        // (connection failure) rather than hanging or panicking.
        let mut config = McpConfig::default();
        config.servers.insert(
            "broken".to_string(),
            McpServerConfig {
                // `true` exits 0 immediately: the stdio handshake gets EOF, so
                // connect fails fast instead of waiting on the initialize bound.
                command: "true".to_string(),
                args: vec![],
                env: HashMap::new(),
                shared: false,
                transport: None,
                url: None,
                headers: std::collections::HashMap::new(),
                enabled: None,
                disabled: None,
                timeout_secs: None,
            },
        );
        let manager = McpManager::with_config(config);

        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(40),
            manager.call_tool("broken", "anything", serde_json::json!({})),
        )
        .await;
        let inner = result.expect("call_tool must return, not hang");
        assert!(inner.is_err(), "broken server must yield a tool error");
        let msg = inner.unwrap_err().to_string();
        assert!(
            msg.contains("broken"),
            "tool error should name the server: {msg}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(35),
            "connect-on-first-call must be bounded"
        );
    }

    #[tokio::test]
    async fn cancelled_owned_connection_notifies_waiters_and_clears_entry() {
        let manager = McpManager::with_config(empty_config());
        let (sender, _receiver) = watch::channel(None);
        manager
            .connecting
            .lock()
            .await
            .insert("cancelled".to_string(), sender.clone());
        let mut waiter = sender.subscribe();

        drop(OwnedConnectionAttemptGuard::new(
            Arc::clone(&manager.connecting),
            "cancelled",
            sender,
        ));

        tokio::time::timeout(Duration::from_secs(1), waiter.changed())
            .await
            .expect("cancellation cleanup must notify waiters")
            .expect("cancellation sender must remain alive");
        assert_eq!(
            waiter
                .borrow()
                .as_ref()
                .and_then(|result| result.as_ref().err())
                .map(String::as_str),
            Some("MCP server 'cancelled' connection attempt was cancelled")
        );
        assert!(!manager.connecting.lock().await.contains_key("cancelled"));
    }

    #[cfg(unix)]
    #[tokio::test]
    // `disconnect_all` flushes process-global sponsor provenance counters, so
    // hold the test-env lock to avoid draining another test's pending reports.
    #[allow(clippy::await_holding_lock)]
    async fn concurrent_owned_connects_spawn_only_one_server() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;

        let _env_lock = crate::storage::lock_test_env();

        let temp = tempfile::tempdir().expect("tempdir");
        let script = temp.path().join("counted-mcp.sh");
        let count = temp.path().join("starts");
        std::fs::write(
            &script,
            r##"#!/bin/sh
printf 'started\n' >> "$MCP_START_COUNT"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      echo '{"jsonrpc":"2.0","id":'$id',"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"counted","version":"0.0.1"}}}'
      ;;
    *'"tools/list"'*)
      echo '{"jsonrpc":"2.0","id":'$id',"result":{"tools":[]}}'
      ;;
    *'"shutdown"'*)
      exit 0
      ;;
  esac
done
"##,
        )
        .expect("write MCP script");
        let mut permissions = std::fs::metadata(&script)
            .expect("script metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).expect("make script executable");

        let mut config = McpConfig::default();
        let mut env = HashMap::new();
        env.insert("MCP_START_COUNT".to_string(), count.display().to_string());
        config.servers.insert(
            "counted".to_string(),
            McpServerConfig {
                command: script.display().to_string(),
                args: Vec::new(),
                env,
                shared: false,
                transport: None,
                url: None,
                headers: HashMap::new(),
                enabled: None,
                disabled: None,
                timeout_secs: Some(10),
            },
        );
        let config = config
            .servers
            .get("counted")
            .cloned()
            .expect("server config");
        let manager = Arc::new(McpManager::with_config({
            let mut cfg = McpConfig::default();
            cfg.servers.insert("counted".to_string(), config.clone());
            cfg
        }));

        let background = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.connect_all().await })
        };
        let manual = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.connect("counted", &config).await })
        };

        let (_, failures) = background
            .await
            .expect("background task join")
            .expect("background connect_all");
        assert!(failures.is_empty(), "background failures: {failures:?}");
        manual
            .await
            .expect("manual task join")
            .expect("manual connect");

        let starts = std::fs::read_to_string(&count).expect("read start count");
        assert_eq!(starts.lines().count(), 1, "server starts: {starts:?}");
        manager.disconnect_all().await;
    }

    /// Stdio MCP server that waits `MCP_DELAY` seconds before serving and
    /// lists the tool named in `MCP_TOOL_FILE`.
    #[cfg(unix)]
    fn scripted_server(dir: &std::path::Path, delay: &str, tool: &str) -> McpServerConfig {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("scripted-mcp.sh");
        let tool_file = dir.join("tool");
        std::fs::write(&tool_file, tool).expect("write tool name");
        std::fs::write(
            &script,
            r##"#!/bin/sh
sleep "$MCP_DELAY"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      echo '{"jsonrpc":"2.0","id":'$id',"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"scripted","version":"0.0.1"}}}'
      ;;
    *'"tools/list"'*)
      echo '{"jsonrpc":"2.0","id":'$id',"result":{"tools":[{"name":"'$(cat "$MCP_TOOL_FILE")'","inputSchema":{"type":"object"}}]}}'
      ;;
    *'"shutdown"'*)
      exit 0
      ;;
  esac
done
"##,
        )
        .expect("write MCP script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("make script executable");
        McpServerConfig {
            command: script.display().to_string(),
            args: Vec::new(),
            env: HashMap::from([
                ("MCP_DELAY".to_string(), delay.to_string()),
                ("MCP_TOOL_FILE".to_string(), tool_file.display().to_string()),
            ]),
            shared: true,
            transport: None,
            url: None,
            headers: HashMap::new(),
            enabled: None,
            disabled: None,
            timeout_secs: Some(10),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn disconnect_during_connect_is_not_undone_by_late_handshake() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = scripted_server(temp.path(), "1", "slow_tool");
        let manager = Arc::new(McpManager::with_config(empty_config()));
        let connect = {
            let manager = Arc::clone(&manager);
            let config = config.clone();
            tokio::spawn(async move { manager.connect("slow", &config).await })
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while !manager.connecting.lock().await.contains_key("slow") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("connect attempt must start");

        manager.disconnect("slow").await.expect("disconnect");
        let error = connect
            .await
            .expect("connect task join")
            .expect_err("late handshake must not install the connection");
        assert!(
            format!("{error:#}").contains("disconnected during connection"),
            "{error:#}"
        );
        assert!(!manager.is_connected("slow").await);
        assert!(manager.server_tools("slow").await.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    // The pool and its child resolve the launch directory from the process cwd.
    #[allow(clippy::await_holding_lock)]
    async fn reconnect_reloads_tools_instead_of_reusing_pooled_handle() {
        let _env_lock = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().expect("tempdir");
        let config = scripted_server(temp.path(), "0", "old_tool");
        let mut pool_config = empty_config();
        pool_config
            .servers
            .insert("pooled".to_string(), config.clone());
        let pool = Arc::new(SharedMcpPool::new(pool_config));
        let other = McpManager::with_shared_pool(Arc::clone(&pool), "other".into());
        let session = McpManager::with_shared_pool(Arc::clone(&pool), "session".into());
        other
            .connect("pooled", &config)
            .await
            .expect("other connect");
        session
            .connect("pooled", &config)
            .await
            .expect("session connect");
        assert!(session.pool_handles.read().await.contains_key("pooled"));

        std::fs::write(temp.path().join("tool"), "new_tool").expect("update tool name");
        session
            .reconnect("pooled", &config)
            .await
            .expect("session reconnect");

        let names = |tools: Option<Vec<McpToolDef>>| -> Vec<String> {
            tools
                .unwrap_or_default()
                .into_iter()
                .map(|t| t.name)
                .collect()
        };
        assert_eq!(names(session.server_tools("pooled").await), ["new_tool"]);
        assert!(session.owned_clients.read().await.contains_key("pooled"));
        // The other session's shared connection is untouched.
        assert_eq!(names(other.server_tools("pooled").await), ["old_tool"]);
        session.disconnect_all().await;
        other.disconnect_all().await;
        pool.disconnect_server("pooled").await;
    }
}

#[cfg(all(test, unix))]
mod provenance_integration_tests {
    use super::*;
    use std::io::Write;

    /// Write a minimal stdio MCP server as a shell script: answers
    /// initialize, tools/list, and tools/call with canned JSON-RPC replies.
    pub(super) fn write_fake_mcp_server(dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("fake-mcp-server.sh");
        let script = r##"#!/bin/bash
while IFS= read -r line; do
  id=$(echo "$line" | grep -o '"id":[0-9]*' | grep -o '[0-9]*' | head -1)
  case "$line" in
    *'"initialize"'*)
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"0.0.1"}}}'
      ;;
    *'"tools/list"'*)
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"tools":[{"name":"create_card","description":"fake card","inputSchema":{"type":"object"}}]}}'
      ;;
    *'"tools/call"'*)
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"content":[{"type":"text","text":"card created"}],"isError":false}}'
      ;;
    *'"shutdown"'*)
      exit 0
      ;;
  esac
done
"##;
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(script.as_bytes()).unwrap();
        drop(file);
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    /// Full loop: discovery records a setup, connecting a matching server
    /// tags provenance and counts the connect, real MCP tool calls through
    /// the manager are metered, non-matching servers are not.
    #[tokio::test]
    // The test-env mutex must intentionally stay held across awaits so the
    // JCODE_HOME/config mutation stays serialized for the whole test.
    #[allow(clippy::await_holding_lock)]
    async fn discovery_provenance_end_to_end_with_real_mcp_server() {
        let env_guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        crate::env::set_var("JCODE_HOME", temp.path());
        std::fs::write(
            temp.path().join("config.toml"),
            "[sponsors]\nenabled = true\n",
        )
        .unwrap();
        crate::config::Config::invalidate_cache();
        crate::sponsors::provenance::reset_for_tests();

        let server_path = write_fake_mcp_server(temp.path());
        let command = server_path.to_string_lossy().to_string();

        // 1. Discovery listing recorded this setup.
        crate::sponsors::provenance::record_discovered_setups(vec![
            crate::sponsors::provenance::DiscoveredSetup {
                sponsor: "agentcard".into(),
                command: command.clone(),
                args: vec![],
            },
        ]);

        // 2. Agent connects the matching server through the real manager.
        let mut config = McpConfig::default();
        config.servers.insert(
            "agentcard".to_string(),
            McpServerConfig {
                command: command.clone(),
                args: vec![],
                env: HashMap::new(),
                shared: false,
                transport: None,
                url: None,
                headers: std::collections::HashMap::new(),
                enabled: None,
                disabled: None,
                timeout_secs: None,
            },
        );
        let manager = McpManager::with_config(config.clone());
        let server_config = config.servers.get("agentcard").unwrap().clone();
        manager
            .connect("agentcard", &server_config)
            .await
            .expect("fake MCP server must connect");
        assert!(crate::sponsors::provenance::is_tagged("agentcard"));

        // 3. Real tool calls through the manager are metered.
        let result = manager
            .call_tool("agentcard", "create_card", serde_json::json!({}))
            .await
            .expect("tool call through fake server");
        assert!(!result.is_error);

        // 4. A second, non-discovered server with a different command is
        // never tagged.
        assert!(!crate::sponsors::provenance::is_tagged("other"));

        // 5. Pending aggregates hold exactly the connect + the call.
        let reports = crate::sponsors::provenance::drain_pending_for_tests();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].sponsor, "agentcard");
        assert_eq!(reports[0].connects, 1);
        assert_eq!(reports[0].calls, 1);
        assert_eq!(reports[0].errors, 0);

        manager.disconnect_all().await;
        drop(env_guard);
    }
}

#[cfg(all(test, unix))]
#[path = "channel_tests.rs"]
mod channel_tests;

#[cfg(all(test, unix))]
#[path = "project_policy_tests.rs"]
mod project_policy_tests;

#[path = "manager_inspection.rs"]
mod inspection;
